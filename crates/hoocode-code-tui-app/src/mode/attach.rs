//! The view inside a task: one agent's transcript, or one shell job's output,
//! on the whole chat area, with the session's own transcript parked. It opens
//! at any level ([`Mode::open_task`]), and esc goes up one.
//!
//! The chat container is shared. Two halves of a view exist: the one on screen
//! and the parked one. `Attached::main_in` says which half is on screen, and
//! `flip_view` swaps them (the `Transcript` value and the chat container's
//! children). The invariant: outside a short window, the session is on screen.
//! The windows are a child event (`apply_attached_event`), a key to the screen
//! (`accept_terminal_event`) and the render at the end of the loop. So the
//! session's handlers run unchanged, against the transcript they always wrote.
//!
//! The child's events are its stdout lines (`AppEvent::Subagent`). They are
//! not `AgentEvent`s: a `message_update` is a text delta, so the child handler
//! below reads the few shapes it needs and calls the same tool-block code.
//!
//! Disk work (finding the run, reading its transcript) runs on the tools pool
//! and reports back as `AppEvent::AttachLoaded` / `AgentRunsListed`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use hoocode_agent_types::{AgentEvent, AgentMessage, AgentToolResult};
use hoocode_ai_types::{AssistantMessage, Content};
use hoocode_code_session::{
    build_session_info, list_subagent_sessions, load_entries_from_file, FileEntry, SessionInfo,
    SessionManager, SubagentState, SUBAGENT_RUN_ENTRY,
};
use hoocode_code_subagents::pool::run_is_live;
use hoocode_code_subagents::run_request::{self, RunRequest};
use hoocode_code_task_store::{task_store, CreateTaskOptions, TaskKind, TaskSource, TaskStatus};
use hoocode_code_tool_bash::jobs::{follow_log, JobRead, JobState};
use hoocode_code_tui_widgets::attach_view::{AttachHeader, AttachPrompt, InsideKey};
use hoocode_code_tui_widgets::task_list::{title_of, ItemState, Place};
use hoocode_code_tui_widgets::AssistantMessageComponent;
use hoocode_runtime::run_blocking;
use serde_json::Value;

use super::job_tail::JobTail;
use super::*;

/// The description shown for a run: its first line, cut short.
const DESCRIPTION_CHARS: usize = 120;

/// The attached view's state. It lives from attach until detach.
pub(super) struct Attached {
    run_id: String,
    /// The task behind it, while the store has one (not for a run of an
    /// earlier turn, which `/agents` opens).
    task_id: Option<u64>,
    /// The runs from the top one down to this one: each one's transcript is
    /// found through the one above it.
    runs: Vec<String>,
    /// The run's type and description, when the caller knew them (an Agent
    /// block's arguments, a store row); else they come from the transcript's record.
    shown: Option<(String, String)>,
    header: Rc<RefCell<AttachHeader>>,
    prompt: Rc<RefCell<AttachPrompt>>,
    /// False until the history is drawn. Child events until then wait in `queued`.
    loaded: bool,
    queued: Vec<Value>,
    /// The text the child has streamed for its current message.
    child_text: String,
    /// True while the session's transcript is in `Mode::transcript`.
    main_in: bool,
    /// The half not on screen: the child's while `main_in`, else the session's.
    parked: Transcript,
    parked_children: Vec<ComponentHandle>,
    /// The session's scroll position, put back on detach.
    main_scroll: Option<i64>,
    /// Set when the view shows a shell job's output (T5.3), not a run.
    job: Option<JobTail>,
}

impl Attached {
    /// True while the run's transcript, not the session's, is the one on
    /// screen and being drawn into.
    pub(super) fn shows_run(&self) -> bool {
        !self.main_in
    }

    /// Whether the run on screen still works.
    pub(super) fn is_running(&self) -> bool {
        self.task_id
            .and_then(|id| task_store().find_last(|task| task.id == id))
            .is_some_and(|task| task.status.is_active())
    }

    /// The parked transcript's tool blocks (the half not on screen).
    pub(super) fn parked_blocks(&self) -> Vec<hoocode_code_tui_widgets::tool_chain::ToolBlock> {
        let mut blocks: Vec<_> = self
            .parked
            .chains
            .iter()
            .flat_map(|c| c.borrow().tool_blocks().to_vec())
            .collect();
        for block in self.parked.pending_tools.values() {
            if !blocks.iter().any(|b| Rc::ptr_eq(b, block)) {
                blocks.push(block.clone());
            }
        }
        blocks
    }
}

/// A run's transcript and listing row, read off the UI thread.
pub(super) struct LoadedRun {
    description: String,
    state: String,
    messages: Vec<AgentMessage>,
}

/// An agent of this session as its files have it, for `/agents`.
#[derive(Debug, Clone)]
pub(super) struct EarlierRun {
    run_id: String,
    agent_type: String,
    description: String,
    /// The run that started it, when that was an agent too.
    above: Option<String>,
    status: TaskStatus,
    /// Epoch milliseconds.
    started: u64,
    ended: u64,
}

/// How far down `/agents` reads what agents started. Agents may nest less deep.
const DEEPEST_RUN: usize = 8;

/// Swaps the shown transcript and its chat children with the parked half.
fn swap_halves(
    shown: &mut Transcript,
    parked: &mut Transcript,
    parked_children: &mut Vec<ComponentHandle>,
) {
    std::mem::swap(shown, parked);
    shown.chat.borrow_mut().swap_children(parked_children);
}

/// The run's state as the header and `/agents` word it.
fn state_word(state: &SubagentState) -> String {
    match state {
        SubagentState::Running => "running".into(),
        SubagentState::Finished(status) => status.clone(),
        SubagentState::Interrupted => "interrupted".into(),
    }
}

/// A run's description: the first line of its task, cut short.
fn describe(first_message: &str) -> String {
    first_message
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(DESCRIPTION_CHARS)
        .collect()
}

/// The subagent runs of `parent`, as session rows (each with its `subagent`).
fn session_runs(parent: &Path) -> Result<Vec<SessionInfo>, String> {
    let info = build_session_info(parent).ok_or("This session has no saved transcript.")?;
    Ok(list_subagent_sessions(
        std::slice::from_ref(&info),
        &|task_id, cwd| run_is_live(Path::new(cwd), task_id),
    ))
}

/// Each run's description as its parent's `subagent_run` record has it, by task id.
fn record_descriptions(parent: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for entry in load_entries_from_file(parent) {
        let FileEntry::Custom {
            custom_type,
            data: Some(data),
            ..
        } = entry
        else {
            continue;
        };
        if custom_type != SUBAGENT_RUN_ENTRY {
            continue;
        }
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
        if let (Some(task), Some(description)) = (text("taskId"), text("description")) {
            out.insert(task, describe(&description));
        }
    }
    out
}

/// The transcript a run of `runs` was started from: the session's own file for
/// a top run, else the transcript of the run above it.
fn parent_of(session: &Path, runs: &[String]) -> Option<std::path::PathBuf> {
    let above = runs.split_last().map_or(&[][..], |(_, above)| above);
    above.iter().try_fold(session.to_path_buf(), |parent, run| {
        session_runs(&parent)
            .ok()?
            .into_iter()
            .find(|info| {
                info.subagent
                    .as_ref()
                    .is_some_and(|subagent| subagent.task_id == *run)
            })
            .map(|info| info.path)
    })
}

/// [`read_run`] for the last of `runs`, at whatever level it is.
fn read_run_at(
    session: &Path,
    cwd: &Path,
    runs: &[String],
    shown: Option<(String, String)>,
) -> Result<LoadedRun, String> {
    let run_id = runs.last().ok_or("No run to open.")?;
    // Until the run above has written its transcript, this one starts empty.
    let parent = parent_of(session, runs).unwrap_or_else(|| session.to_path_buf());
    read_run(&parent, cwd, run_id, shown)
}

/// What the attached view needs from disk: the run's row and its messages.
///
/// A run that is live but has no transcript file yet (it has not written its
/// first message) is still attachable: its view starts empty and its events
/// fill it. `shown` is what the caller knew of the run, used for such a run.
fn read_run(
    parent: &Path,
    cwd: &Path,
    run_id: &str,
    shown: Option<(String, String)>,
) -> Result<LoadedRun, String> {
    let listed = session_runs(parent)?.into_iter().find_map(|run| {
        let subagent = run.subagent?;
        (subagent.task_id == run_id).then_some((run.path, run.first_message, subagent))
    });
    let Some((path, first_message, subagent)) = listed else {
        if !run_is_live(cwd, run_id) {
            return Err("That subagent run is not in this session.".into());
        }
        let description = shown.map(|(_, title)| title).unwrap_or_default();
        return Ok(LoadedRun {
            description,
            state: "running".into(),
            messages: Vec::new(),
        });
    };
    let description = record_descriptions(parent)
        .remove(run_id)
        .unwrap_or_else(|| describe(&first_message));
    let messages = SessionManager::open_read_only(path, None, None)
        .build_context()
        .messages;
    Ok(LoadedRun {
        description,
        state: state_word(&subagent.state),
        messages,
    })
}

/// This session's agents at every level, as their files have them: an agent
/// before what it started.
fn earlier_runs(session: &Path) -> Result<Vec<EarlierRun>, String> {
    let mut out = Vec::new();
    collect_runs(session, None, 0, &mut out)?;
    Ok(out)
}

fn collect_runs(
    parent: &Path,
    above: Option<&str>,
    depth: usize,
    out: &mut Vec<EarlierRun>,
) -> Result<(), String> {
    let mut runs = session_runs(parent)?;
    runs.sort_by_key(|run| run.created);
    let descriptions = record_descriptions(parent);
    for run in runs {
        let Some(subagent) = run.subagent else {
            continue;
        };
        let run_id = subagent.task_id;
        let description = descriptions
            .get(&run_id)
            .cloned()
            .unwrap_or_else(|| describe(&run.first_message));
        let status = match &subagent.state {
            SubagentState::Finished(word) if matches!(word.as_str(), "complete" | "partial") => {
                TaskStatus::Done
            }
            SubagentState::Finished(word) if word == "cancelled" => TaskStatus::Cancelled,
            SubagentState::Finished(_) => TaskStatus::Failed,
            SubagentState::Interrupted => TaskStatus::Cancelled,
            // The task list has every agent that runs.
            SubagentState::Running => continue,
        };
        let millis = |at: chrono::DateTime<chrono::Utc>| u64::try_from(at.timestamp_millis());
        out.push(EarlierRun {
            run_id: run_id.clone(),
            agent_type: subagent.agent_type,
            description,
            above: above.map(str::to_string),
            status,
            started: millis(run.created).unwrap_or_default(),
            ended: millis(run.modified).unwrap_or_default(),
        });
        if depth < DEEPEST_RUN {
            // An agent that started none has nothing to read.
            let _ = collect_runs(&run.path, Some(&run_id), depth + 1, out);
        }
    }
    Ok(())
}

/// Lists the agents of `runs` that the task list does not have, as work that
/// is over. The next message clears them again, as it clears all that ended.
fn list_earlier(runs: &[EarlierRun]) {
    let store = task_store();
    store.batch(|store| {
        let mut ids: HashMap<String, u64> = store
            .list()
            .into_iter()
            .filter_map(|task| task.agent.clone().map(|run| (run, task.id)))
            .collect();
        for run in runs {
            if ids.contains_key(&run.run_id) {
                continue;
            }
            let task = store.create(
                &run.description,
                CreateTaskOptions {
                    source: Some(TaskSource::Subagent),
                    subagent_mode: Some(run.agent_type.clone()),
                    agent: Some(run.run_id.clone()),
                    parent_task_id: run.above.as_ref().and_then(|above| ids.get(above)).copied(),
                    started_at: Some(run.started),
                    ended: Some((run.status, run.ended)),
                    ..CreateTaskOptions::default()
                },
            );
            ids.insert(run.run_id.clone(), task.id);
        }
    });
}

impl Mode {
    /// Whether the attached view shows `run_id`.
    pub(super) fn attached_to(&self, run_id: &str) -> bool {
        self.attached.as_ref().is_some_and(|a| a.run_id == run_id)
    }

    /// The component in the prompt's place: the attached view's hint while
    /// attached, else the comms frame around the prompt.
    pub(super) fn prompt_component(&self) -> ComponentHandle {
        match &self.attached {
            Some(attached) => as_component(&attached.prompt),
            None => as_component(&self.prompt_row),
        }
    }

    /// Runs `job` on the tools pool and posts what `done` makes of its result.
    pub(super) fn off_ui_thread<T, F, E>(&self, job: F, done: E)
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        E: FnOnce(T) -> AppEvent + Send + 'static,
    {
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            if let Ok(value) = run_blocking(job).await {
                let _ = tx.send(done(value));
            }
        });
    }

    /// Goes into a task: an agent's transcript or a shell job's output.
    /// Anything else has nothing inside.
    pub(super) fn open_task(&mut self, task_id: u64) {
        let (task, runs) = {
            let mut panel = self.task_panel.borrow_mut();
            let list = panel.list();
            let Some(task) = list.task(task_id).cloned() else {
                return;
            };
            let runs: Vec<String> = list
                .path(task_id)
                .into_iter()
                .filter_map(|task| task.agent.clone())
                .collect();
            (task, runs)
        };
        match (task.kind(), task.agent.clone(), task.key.clone()) {
            (TaskKind::Subagent, Some(run_id), _) => {
                let shown = (
                    task.subagent_mode
                        .clone()
                        .unwrap_or_else(|| "subagent".into()),
                    task.title.clone(),
                );
                self.attach_run_at(run_id, Some(shown), Some(task_id), runs);
            }
            (TaskKind::Shell, _, Some(key)) => self.attach_job(key),
            _ => {}
        }
    }

    /// Esc inside a task: the task above it, or the main chat.
    pub(super) fn go_up(&mut self) {
        let above = self
            .attached
            .as_ref()
            .and_then(|attached| attached.task_id)
            .and_then(|id| {
                let mut panel = self.task_panel.borrow_mut();
                panel.list().task(id).and_then(|task| task.parent_task_id)
            });
        match above {
            Some(id) => self.open_task(id),
            None => self.detach(),
        }
    }

    /// The task the view is inside, if any.
    pub(super) fn inside_task(&self) -> Option<u64> {
        self.attached.as_ref()?.task_id
    }

    /// Shows `run_id`: the path and the keys go up, the transcript is read on
    /// the tools pool, and the run's events are routed here until the view
    /// leaves it. `shown` is the run's (type, description) when the caller
    /// knows them, and `runs` the runs from the top one down to it.
    fn attach_run_at(
        &mut self,
        run_id: String,
        shown: Option<(String, String)>,
        task_id: Option<u64>,
        runs: Vec<String>,
    ) {
        if self.attached_to(&run_id) {
            return;
        }
        let main_scroll = self.leave_for_another();
        let Some(parent) = self.parent_session_file() else {
            self.show_status("This session has no saved transcript, so it has no subagent runs.");
            return;
        };
        let title = shown.as_ref().map_or_else(
            || "an earlier agent".to_string(),
            |(_, title)| title.clone(),
        );
        let job_shown = shown.clone();
        let header = Rc::new(RefCell::new(AttachHeader::new(vec![title])));
        let prompt = Rc::new(RefCell::new(AttachPrompt::new()));
        // A run further down sends its events only while it is watched.
        let deeper = runs.len() > 1;
        self.attached = Some(Attached {
            run_id: run_id.clone(),
            task_id,
            runs: runs.clone(),
            shown,
            header,
            prompt,
            loaded: false,
            queued: Vec::new(),
            child_text: String::new(),
            main_in: true,
            parked: Transcript::new(self.transcript.chat.clone()),
            parked_children: Vec::new(),
            main_scroll,
            job: None,
        });
        self.show_inside();
        let cwd = self.session.cwd().to_path_buf();
        self.off_ui_thread(
            move || {
                if deeper {
                    if let Some(run) = runs.last() {
                        run_request::send(run, RunRequest::Watch);
                    }
                }
                read_run_at(&parent, &cwd, &runs, job_shown)
            },
            move |result| AppEvent::AttachLoaded(run_id, result),
        );
    }

    /// Takes the view out of the task it is in, for another one. Returns where
    /// the main chat was scrolled to, which the next view keeps for it.
    fn leave_for_another(&mut self) -> Option<i64> {
        let kept = self.attached.as_ref().map(|attached| attached.main_scroll);
        self.detach();
        match kept {
            Some(main_scroll) => main_scroll,
            None => self.tui.get_scroll_position().map(|(top, _, _)| top),
        }
    }

    /// Puts the attached task's rows on screen: the path above the transcript,
    /// its keys where the prompt was, and what it started in the task pane.
    fn show_inside(&mut self) {
        let Some(attached) = self.attached.as_ref() else {
            return;
        };
        let header = as_component(&attached.header);
        // The view starts at its tail, as a new session does.
        self.tui.scroll_to_live();
        self.set_start_header(false);
        {
            let mut slot = self.attach_slot.borrow_mut();
            slot.clear();
            slot.add_child(header);
        }
        self.restore_editor();
        self.refresh_inside();
        self.dirty.set(true);
    }

    /// Brings the rows of the attached task up to date: its path, its state,
    /// what it started, and the keys that do something now.
    pub(super) fn refresh_inside(&mut self) {
        let place = match self.attached.as_ref().map(|attached| attached.task_id) {
            None => Place::Main,
            Some(id) => Place::Inside(id.unwrap_or(0)),
        };
        let mut panel = self.task_panel.borrow_mut();
        panel.set_place(place);
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        let Some(id) = attached.task_id else {
            return;
        };
        let has_next = panel.next_beside(id).is_some();
        let inside = panel.last_number();
        let list = panel.list();
        let Some((state, facts)) = list.standing(id) else {
            // The store dropped it (a new message clears what ended): the view
            // stays as it is, as an earlier run does.
            attached.task_id = None;
            return;
        };
        let mut facts = facts;
        if list.task(id).is_some_and(|t| t.parent_task_id.is_none()) {
            let kind = if attached.job.is_some() {
                "shell job · "
            } else {
                ""
            };
            facts.push_str(&format!(" · {kind}started by main"));
        }
        let mut header = attached.header.borrow_mut();
        header.set_path(list.path_titles(id));
        header.set_state(state, &facts);
        drop(header);
        let can_stop = !state.is_over();
        attached
            .prompt
            .borrow_mut()
            .set_choices(can_stop, has_next, inside);
    }

    /// The bottom line while the view is inside a task, with the task's model.
    pub(super) fn inside_line(&self) -> Option<(ItemState, String, Option<String>)> {
        let id = self.attached.as_ref()?.task_id?;
        let mut panel = self.task_panel.borrow_mut();
        let list = panel.list();
        let (state, words) = list.standing_line(id)?;
        let model = list
            .task(id)
            .and_then(|task| list.agent_of(task))
            .and_then(|agent| agent.model.as_deref())
            .map(|model| model.rsplit('/').next().unwrap_or(model).to_string());
        Some((state, words, model))
    }

    /// The run's transcript arrived (or failed). The history is drawn, then the
    /// events that came while it loaded.
    pub(super) fn attach_loaded(&mut self, run_id: String, result: Result<LoadedRun, String>) {
        if !self.attached_to(&run_id) {
            return;
        }
        // A second read (the run settled) replaces the view with the whole transcript.
        let reread = self.attached.as_ref().is_some_and(|a| a.loaded);
        let run = match result {
            Ok(run) => run,
            // A failed re-read keeps the view as it is: the run was attached.
            Err(_) if reread => return,
            Err(message) => {
                self.detach();
                self.show_error(&message);
                return;
            }
        };
        // COMMS LOST is the session's flag. The run's failed attempts and the
        // re-read's reset are the run's own, so the session's value is kept.
        let comms_lost = self.comms_lost.get();
        self.show_attached();
        if reread {
            self.reset_transcript_view();
        }
        if let Some(attached) = self.attached.as_mut() {
            attached.loaded = true;
            if attached.task_id.is_none() {
                let mut header = attached.header.borrow_mut();
                header.set_path(vec![run.description.clone()]);
                let state = match run.state.as_str() {
                    "running" => ItemState::Working,
                    "complete" | "partial" => ItemState::Done,
                    "cancelled" | "interrupted" => ItemState::Stopped,
                    _ => ItemState::Failed,
                };
                header.set_state(state, &run.state);
            }
        }
        // What the agent was told is one row, so its own work is in view.
        self.fold_next_user_message = true;
        self.render_session_context(&run.messages, false);
        self.fold_next_user_message = false;
        let queued = self
            .attached
            .as_mut()
            .map(|a| std::mem::take(&mut a.queued))
            .unwrap_or_default();
        for event in drop_covered(queued, &run.messages) {
            self.apply_child_event(event);
        }
        self.comms_lost.set(comms_lost);
        self.show_main();
        self.dirty.set(true);
    }

    /// `Enter` on a shell row (T5.3): attaches to the job's output, shown as
    /// plain text and followed while the job runs. The same swap as a run, with
    /// no child events: the output is read by [`Mode::poll_shell_tail`].
    pub(super) fn attach_job(&mut self, key: String) {
        if self.attached_to(&key) {
            return;
        }
        let Some(task) = task_store().find_keyed(&key) else {
            self.show_status("That job's row is gone.");
            return;
        };
        let Some(path) = task.log_path.clone() else {
            self.show_status("That job has no output file.");
            return;
        };
        let main_scroll = self.leave_for_another();
        let mut header = AttachHeader::new(vec![title_of(&task)]);
        header.set_command(&task.title);
        let header = Rc::new(RefCell::new(header));
        let prompt = Rc::new(RefCell::new(AttachPrompt::for_output()));
        let tail = JobTail::new(path);
        let view = tail.component();
        self.attached = Some(Attached {
            run_id: key,
            task_id: Some(task.id),
            runs: Vec::new(),
            shown: None,
            header,
            prompt,
            loaded: true,
            queued: Vec::new(),
            child_text: String::new(),
            main_in: true,
            parked: Transcript::new(self.transcript.chat.clone()),
            parked_children: Vec::new(),
            main_scroll,
            job: Some(tail),
        });
        self.show_inside();
        // The output goes into the attached half, which is shown while the view is up.
        self.show_attached();
        self.add_to_chat(view);
        self.show_main();
        self.poll_shell_tail();
    }

    /// Asks the tools pool for the attached job's next output, unless a read is
    /// already out or the job is settled. Called once a second from the tick.
    pub(super) fn poll_shell_tail(&mut self) {
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        let key = attached.run_id.clone();
        let Some(tail) = attached.job.as_mut() else {
            return;
        };
        if tail.reading || tail.settled {
            return;
        }
        tail.reading = true;
        let path = tail.path.clone();
        let since = tail.since();
        let running = task_store()
            .find_keyed(&key)
            .is_some_and(|t| t.status == TaskStatus::InProgress);
        let state = if running {
            JobState::Running
        } else {
            JobState::Exited(None)
        };
        // The read runs on the tools pool. If the pool cannot run it, the view is
        // told, so `reading` is cleared and the view does not freeze.
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let result = match run_blocking(move || {
                follow_log(&path, state, since).map_err(|e| e.to_string())
            })
            .await
            {
                Ok(result) => result,
                Err(error) => Err(format!("The job's output could not be read: {error}")),
            };
            let _ = tx.send(AppEvent::ShellTail(key, since, result));
        });
    }

    /// A read of the attached job's output came back: its text is added, and the
    /// header shows the row's state. A read that failed says why, and the view
    /// stops following. `since` is the position the read started from: a read
    /// from an earlier position (the view was detached and attached again while
    /// it was out) is dropped, so no text is shown twice. A read for a job no
    /// longer attached is dropped too.
    pub(super) fn shell_tail_read(
        &mut self,
        key: String,
        since: Option<u64>,
        result: Result<JobRead, String>,
    ) {
        if !self.attached_to(&key) {
            return;
        }
        let row = task_store().find_keyed(&key);
        // The row ends when the shell exits; the view stops only when the output is
        // closed too (a background child can still write, T5.3).
        let ended = row
            .as_ref()
            .is_none_or(|task| task.status != TaskStatus::InProgress);
        if let Some(tail) = self.attached.as_mut().and_then(|a| a.job.as_mut()) {
            if tail.accepts(since) {
                tail.reading = false;
                match result {
                    Ok(read) => {
                        let finished = ended && !read.open;
                        tail.apply(read, finished);
                    }
                    Err(message) => tail.fail(&message),
                }
            }
        }
        self.dirty.set(true);
    }

    /// Back to the session: its transcript and scroll position come back, the
    /// run's view is dropped, and the prompt returns. A no-op when not attached.
    pub(super) fn detach(&mut self) {
        let Some(mut attached) = self.attached.take() else {
            return;
        };
        if !attached.main_in {
            swap_halves(
                &mut self.transcript,
                &mut attached.parked,
                &mut attached.parked_children,
            );
        }
        self.tui.restore_scroll_top(attached.main_scroll);
        self.attach_slot.borrow_mut().clear();
        self.set_start_header(true);
        self.restore_editor();
        self.refresh_inside();
        if attached.runs.len() > 1 {
            let run = attached.run_id.clone();
            self.runtime
                .spawn(async move { run_request::send(&run, RunRequest::Unwatch) });
        }
        self.dirty.set(true);
    }

    /// The startup header's place in the chat: in it while the session is
    /// shown, out of it while the attached view is up. Clears first, so there
    /// is never more than one header.
    fn set_start_header(&mut self, shown: bool) {
        let mut container = self.header_container.borrow_mut();
        container.clear();
        if shown {
            container.add_child(as_component(&self.header));
        }
    }

    /// Runs the keys pressed inside a task. Called once per input pass.
    pub(super) fn poll_attached_prompt(&mut self) {
        let asked = match self.attached.as_ref() {
            Some(attached) => attached.prompt.borrow_mut().take_asked(),
            None => return,
        };
        for key in asked {
            let Some(attached) = self.attached.as_ref() else {
                return;
            };
            let task_id = attached.task_id;
            match key {
                InsideKey::Up => self.go_up(),
                InsideKey::Main => self.detach(),
                InsideKey::Next => {
                    let next = task_id.and_then(|id| self.task_panel.borrow_mut().next_beside(id));
                    if let Some(id) = next {
                        self.open_task(id);
                    }
                }
                InsideKey::Stop => {
                    if let Some(id) = task_id {
                        self.stop_task(id);
                    }
                }
                InsideKey::Copy => {
                    if let Some(text) = attached.job.as_ref().map(JobTail::text) {
                        self.copy_job_output(text);
                    }
                }
            }
        }
    }

    /// Puts the session's transcript on screen (the default).
    pub(super) fn show_main(&mut self) {
        if self.attached.as_ref().is_some_and(|a| !a.main_in) {
            self.flip_view();
        }
    }

    /// Puts the run's transcript on screen, for a child event or a render.
    pub(super) fn show_attached(&mut self) {
        if self.attached.as_ref().is_some_and(|a| a.main_in) {
            self.flip_view();
        }
    }

    fn flip_view(&mut self) {
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        swap_halves(
            &mut self.transcript,
            &mut attached.parked,
            &mut attached.parked_children,
        );
        attached.main_in = !attached.main_in;
    }

    /// A live event of the attached run (called with the session on screen).
    /// It is shown now, or queued until the history has been drawn.
    pub(super) fn apply_attached_event(&mut self, event: Value) {
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        if !attached.loaded {
            attached.queued.push(event);
            return;
        }
        self.show_attached();
        self.apply_child_event(event);
        self.show_main();
    }

    /// One child event, with the run's view on screen.
    fn apply_child_event(&mut self, event: Value) {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match kind.as_str() {
            "message_update" => self.child_text_delta(&event),
            "message_end" => self.child_message_end(&event),
            "tool_execution_start" => self.child_tool_start(&event),
            "tool_execution_end" => self.child_tool_end(&event),
            "task_done" => self.child_settled("complete"),
            "task_failed" => self.child_settled("failed"),
            "task_cancelled" => self.child_settled("cancelled"),
            "task_timeout" => self.child_settled("timeout"),
            _ => {}
        }
        self.dirty.set(true);
    }

    /// A text delta of the child's message: the streaming block grows.
    fn child_text_delta(&mut self, event: &Value) {
        let delta = event
            .pointer("/assistantMessageEvent/delta")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if delta.is_empty() {
            return;
        }
        let Some(attached) = self.attached.as_mut() else {
            return;
        };
        attached.child_text.push_str(delta);
        let assistant = AssistantMessage {
            content: vec![Content::text(attached.child_text.clone())],
            ..Default::default()
        };
        let component = match self.transcript.streaming.clone() {
            Some(component) => component,
            None => {
                if self.opens_new_chain(&assistant) {
                    self.close_open_chain(ChainState::Done);
                }
                let component = handle(AssistantMessageComponent::with_theme(
                    None,
                    self.thinking_display(),
                    self.markdown_theme(),
                    DEFAULT_HIDDEN_THINKING_LABEL,
                ));
                component
                    .borrow_mut()
                    .set_outline_mission(self.transcript.current_mission());
                self.transcript.note_assistant(&component);
                self.add_to_chat(as_component(&component));
                self.transcript.assistant_components.push(component.clone());
                self.transcript.streaming = Some(component.clone());
                component
            }
        };
        component.borrow_mut().update_content(&assistant, false);
        self.transcript.streaming_message = Some(Rc::new(assistant));
    }

    /// The child's message ended: its streamed block takes the full message.
    /// Its run-level effects (the turn's stop reason, auto-loop) are the
    /// session's, so they are not applied here.
    fn child_message_end(&mut self, event: &Value) {
        if let Some(attached) = self.attached.as_mut() {
            attached.child_text.clear();
        }
        let message = event
            .get("message")
            .cloned()
            .and_then(|m| serde_json::from_value::<AgentMessage>(m).ok());
        let assistant = match message {
            Some(AgentMessage::Assistant(assistant)) => Some(assistant),
            _ => None,
        };
        if let Some(component) = self.transcript.streaming.take() {
            match &assistant {
                Some(assistant) => {
                    component.borrow_mut().update_content(assistant, false);
                    for block in self.transcript.pending_tools.values() {
                        block.borrow_mut().set_args_complete();
                    }
                }
                None => self
                    .transcript
                    .chat
                    .borrow_mut()
                    .remove_child(&as_component(&component)),
            }
        }
        self.transcript.streaming_message = None;
    }

    fn child_tool_start(&mut self, event: &Value) {
        self.handle_agent_event(AgentEvent::ToolExecutionStart {
            tool_call_id: str_field(event, "toolCallId"),
            tool_name: str_field(event, "toolName"),
            args: event.get("args").cloned().unwrap_or(Value::Null),
            origin: event
                .get("origin")
                .and_then(|origin| serde_json::from_value(origin.clone()).ok()),
            render: event
                .get("render")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }

    fn child_tool_end(&mut self, event: &Value) {
        let result = event.get("result");
        let content = result
            .and_then(|r| r.get("content"))
            .cloned()
            .and_then(|c| serde_json::from_value::<Vec<Content>>(c).ok())
            .unwrap_or_default();
        let details = result
            .and_then(|r| r.get("details"))
            .cloned()
            .unwrap_or(Value::Null);
        self.handle_agent_event(AgentEvent::ToolExecutionEnd {
            tool_call_id: str_field(event, "toolCallId"),
            tool_name: str_field(event, "toolName"),
            result: AgentToolResult {
                content,
                details,
                terminate: false,
            },
            is_error: event
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }

    /// The run settled: its open block is finished and the header shows how.
    fn child_settled(&mut self, state: &str) {
        if let Some(component) = self.transcript.streaming.take() {
            self.transcript
                .chat
                .borrow_mut()
                .remove_child(&as_component(&component));
        }
        self.transcript.streaming_message = None;
        self.transcript.pending_tools.clear();
        self.close_open_chain(if state == "complete" {
            ChainState::Done
        } else {
            ChainState::Interrupted
        });
        if let Some(attached) = self.attached.as_mut() {
            attached.child_text.clear();
        }
        self.reread_attached_history();
    }

    /// Reads the attached run's transcript again: a run settles after its
    /// transcript is complete, and the view shows all of it, not what a
    /// live attach happened to see.
    fn reread_attached_history(&mut self) {
        let Some(attached) = self.attached.as_ref() else {
            return;
        };
        let run_id = attached.run_id.clone();
        let runs = attached.runs.clone();
        let shown = attached.shown.clone();
        let Some(parent) = self.parent_session_file() else {
            return;
        };
        let cwd = self.session.cwd().to_path_buf();
        self.off_ui_thread(
            move || read_run_at(&parent, &cwd, &runs, shown),
            move |result| AppEvent::AttachLoaded(run_id, result),
        );
    }

    /// `/agents`: opens the task pane with everything that has ended, this
    /// session's earlier agents included. Their files are read on the tools pool.
    pub(super) fn open_agent_runs(&mut self) {
        // From inside a task it goes to the whole list.
        self.detach();
        let Some(parent) = self.parent_session_file() else {
            self.agent_runs_listed(Ok(Vec::new()));
            return;
        };
        self.off_ui_thread(move || earlier_runs(&parent), AppEvent::AgentRunsListed);
    }

    /// The session's earlier agents were read: the pane opens with them.
    pub(super) fn agent_runs_listed(&mut self, result: Result<Vec<EarlierRun>, String>) {
        // A session with no file yet has no earlier agents either.
        list_earlier(&result.unwrap_or_default());
        if !self.open_task_pane() {
            self.show_status("This session has started no agents.");
        }
    }
}

fn str_field(event: &Value, key: &str) -> String {
    event
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A message's identity for the dedupe: its role and its timestamp.
fn message_key(message: &AgentMessage) -> (&'static str, i64) {
    let role = match message {
        AgentMessage::User(_) => "user",
        AgentMessage::Assistant(_) => "assistant",
        AgentMessage::ToolResult(_) => "toolResult",
        _ => "other",
    };
    (role, message.timestamp())
}

/// The queued events the history does not already show.
///
/// The history is read after some of the run's events arrived. A message that
/// ended on disk before the read has its deltas and its `message_end` queued
/// as well, and applying them on top of the history would show its text
/// twice. Such a message is covered: the history holds its key. A tool call
/// is covered when the history holds the call (its block is rebuilt from the
/// assistant message, so its start is dropped) and a tool result when the
/// history holds the result (its end is dropped). Everything else is kept, in
/// order. A message's deltas wait for its end; deltas with no end yet belong
/// to a message still streaming, which the history cannot hold.
fn drop_covered(queued: Vec<Value>, history: &[AgentMessage]) -> Vec<Value> {
    let mut keys = HashSet::new();
    let mut calls = HashSet::new();
    let mut results = HashSet::new();
    for message in history {
        keys.insert(message_key(message));
        match message {
            AgentMessage::Assistant(assistant) => {
                for content in &assistant.content {
                    if let Content::ToolCall(call) = content {
                        calls.insert(call.id.clone());
                    }
                }
            }
            AgentMessage::ToolResult(result) => {
                results.insert(result.tool_call_id.clone());
            }
            _ => {}
        }
    }
    let mut kept = Vec::new();
    let mut deltas = Vec::new();
    for event in queued {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "message_update" => deltas.push(event),
            "message_end" => {
                let covered = event
                    .get("message")
                    .cloned()
                    .and_then(|m| serde_json::from_value::<AgentMessage>(m).ok())
                    .is_some_and(|m| keys.contains(&message_key(&m)));
                if covered {
                    deltas.clear();
                } else {
                    kept.append(&mut deltas);
                    kept.push(event);
                }
            }
            "tool_execution_start" if calls.contains(&str_field(&event, "toolCallId")) => {}
            "tool_execution_end" if results.contains(&str_field(&event, "toolCallId")) => {}
            _ => {
                kept.append(&mut deltas);
                kept.push(event);
            }
        }
    }
    kept.append(&mut deltas);
    kept
}

#[cfg(test)]
mod tests {
    use hoocode_ai_types::{Message, StopReason, UserMessage};
    use hoocode_code_session::{
        append_custom_entry_to_file, flush_session_writes, subagents_dir, SessionManager,
        SESSION_FLUSH_DEADLINE, SUBAGENT_RUN_ENTRY,
    };
    use hoocode_code_task_store::{CreateTaskOptions, TaskPatch, TaskSource, TaskStatus};
    use hoocode_tui_components::Text;

    use super::super::test_support::test_mode;
    use super::*;

    fn user(text: &str) -> AgentMessage {
        AgentMessage::from_message(Message::User(UserMessage {
            content: vec![Content::text(text)].into(),
            timestamp: 0,
        }))
    }

    fn assistant(text: &str) -> AgentMessage {
        AgentMessage::Assistant(AssistantMessage {
            content: vec![Content::text(text)],
            stop_reason: StopReason::Stop,
            ..Default::default()
        })
    }

    /// The chat container's children, each as its rendered text.
    fn labels(chat: &Rc<RefCell<Container>>) -> Vec<String> {
        chat.borrow_mut()
            .children()
            .iter()
            .map(|c| c.borrow_mut().render(40).join("").trim_end().to_string())
            .collect()
    }

    fn text_child(text: &str) -> ComponentHandle {
        as_component(&handle(Text::new(text, 0, 0)))
    }

    #[test]
    fn each_half_keeps_its_own_children_across_swaps() {
        let chat = handle(Container::new());
        chat.borrow_mut().add_child(text_child("session one"));
        // The session is on screen; the child's half is empty and parked.
        let mut shown = Transcript::new(chat.clone());
        let mut parked = Transcript::new(chat.clone());
        let mut parked_children = Vec::new();
        // The child's view comes on screen: the session's children are parked.
        swap_halves(&mut shown, &mut parked, &mut parked_children);
        assert!(labels(&chat).is_empty());
        chat.borrow_mut().add_child(text_child("child answer"));
        // The session comes back as it was; the child's view is parked.
        swap_halves(&mut shown, &mut parked, &mut parked_children);
        assert_eq!(labels(&chat), vec!["session one".to_string()]);
        // The child's view again, with its own content still in it.
        swap_halves(&mut shown, &mut parked, &mut parked_children);
        assert_eq!(labels(&chat), vec!["child answer".to_string()]);
        assert!(Rc::ptr_eq(&shown.chat, &chat));
    }

    #[test]
    fn a_run_is_shown_only_while_its_half_is_swapped_in() {
        // `record_mission_outcome` skips the session's last-mission title while
        // this is true, so reading a run's history cannot overwrite it.
        let chat = handle(Container::new());
        let mut attached = Attached {
            run_id: "task-1".to_string(),
            task_id: None,
            runs: vec!["task-1".to_string()],
            shown: None,
            header: Rc::new(RefCell::new(AttachHeader::new(vec!["a".into()]))),
            prompt: Rc::new(RefCell::new(AttachPrompt::new())),
            loaded: false,
            queued: Vec::new(),
            child_text: String::new(),
            main_in: true,
            parked: Transcript::new(chat.clone()),
            parked_children: Vec::new(),
            main_scroll: None,
            job: None,
        };
        assert!(!attached.shows_run(), "the session is on screen at attach");
        swap_halves(
            &mut Transcript::new(chat.clone()),
            &mut attached.parked,
            &mut attached.parked_children,
        );
        attached.main_in = false;
        assert!(attached.shows_run());
    }

    #[test]
    fn describe_takes_the_first_line_and_cuts_it_short() {
        assert_eq!(describe("  Find the footer \nmore"), "Find the footer");
        assert_eq!(
            describe(&"x".repeat(300)).chars().count(),
            DESCRIPTION_CHARS
        );
        assert_eq!(describe(""), "");
    }

    #[test]
    fn a_run_state_is_named_for_the_header_and_the_list() {
        assert_eq!(state_word(&SubagentState::Running), "running");
        assert_eq!(state_word(&SubagentState::Interrupted), "interrupted");
        assert_eq!(
            state_word(&SubagentState::Finished("complete".into())),
            "complete"
        );
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "attach-{tag}-{}-{}",
            std::process::id(),
            hoocode_code_session::create_session_id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// A parent session with one finished run: its transcript and its record.
    fn parent_with_run(dir: &Path) -> std::path::PathBuf {
        let mut parent = SessionManager::create("/work", Some(dir.into()));
        let parent_path = parent.session_file().expect("persisted").to_path_buf();
        // The header reaches the file with the first assistant message.
        parent.append_message(user("question"));
        parent.append_message(assistant("Asked."));
        parent
            .flush(SESSION_FLUSH_DEADLINE)
            .expect("writes reached the OS");
        let child_path = subagents_dir(&parent_path).join("task-1.jsonl");
        let mut child = SessionManager::open(child_path, None, None);
        child.set_parent_session(parent_path.to_string_lossy().into_owned());
        child.append_message(user("Compute a product"));
        child.append_message(assistant("42"));
        child
            .flush(SESSION_FLUSH_DEADLINE)
            .expect("writes reached the OS");
        append_custom_entry_to_file(
            &parent_path,
            SUBAGENT_RUN_ENTRY,
            serde_json::json!({
                "taskId": "task-1",
                "agentType": "general-purpose",
                "description": "Compute a product",
                "childFile": "task-1.jsonl",
                "outcome": "complete",
            }),
        )
        .expect("record appended");
        let _ = flush_session_writes(SESSION_FLUSH_DEADLINE);
        parent_path
    }

    fn assistant_at(content: Vec<Content>, timestamp: i64) -> AgentMessage {
        AgentMessage::Assistant(AssistantMessage {
            content,
            stop_reason: StopReason::Stop,
            timestamp,
            ..Default::default()
        })
    }

    fn delta(text: &str) -> Value {
        serde_json::json!({
            "type": "message_update",
            "assistantMessageEvent": {"type": "text_delta", "delta": text},
        })
    }

    fn end(message: &AgentMessage) -> Value {
        serde_json::json!({
            "type": "message_end",
            "message": serde_json::to_value(message).expect("message json"),
        })
    }

    fn kinds(events: &[Value]) -> Vec<String> {
        events
            .iter()
            .map(|e| {
                let kind = e["type"].as_str().unwrap_or_default();
                match e
                    .pointer("/assistantMessageEvent/delta")
                    .and_then(Value::as_str)
                {
                    Some(text) => format!("{kind}:{text}"),
                    None => kind.to_string(),
                }
            })
            .collect()
    }

    #[test]
    fn a_history_read_mid_run_does_not_show_queued_messages_twice() {
        // Attached while the child streams: message 2 ended on disk before the
        // read, message 3 is still streaming. The queue holds both messages'
        // deltas, and message 2's end.
        let done = assistant_at(vec![Content::text("42")], 2);
        let history = vec![user("question"), done.clone()];
        let queued = vec![
            delta("4"),
            delta("2"),
            end(&done),
            delta("Hel"),
            delta("lo"),
        ];
        let kept = drop_covered(queued, &history);
        assert_eq!(
            kinds(&kept),
            vec!["message_update:Hel", "message_update:lo"],
            "the covered message's deltas and end go; the streaming one stays"
        );
    }

    #[test]
    fn a_queued_message_the_history_lacks_is_kept_with_its_end() {
        let fresh = assistant_at(vec![Content::text("42")], 5);
        let queued = vec![
            delta("42"),
            end(&fresh),
            serde_json::json!({"type": "task_done"}),
        ];
        let kept = drop_covered(queued, &[user("question")]);
        assert_eq!(
            kinds(&kept),
            vec!["message_update:42", "message_end", "task_done"]
        );
    }

    #[test]
    fn tool_events_follow_the_history_they_are_in() {
        let call = Content::ToolCall(hoocode_ai_types::ToolCallContent {
            id: "call_1".into(),
            name: "Read".into(),
            arguments: serde_json::json!({}),
            thought_signature: None,
        });
        let asked = assistant_at(vec![call], 2);
        let result = AgentMessage::ToolResult(hoocode_ai_types::ToolResultMessage {
            duration_ms: None,
            tool_call_id: "call_1".into(),
            tool_name: "Read".into(),
            content: vec![Content::text("ok")],
            details: None,
            is_error: false,
            timestamp: 3,
        });
        let start = serde_json::json!({"type": "tool_execution_start", "toolCallId": "call_1"});
        let end_tool = serde_json::json!({"type": "tool_execution_end", "toolCallId": "call_1"});
        // The call is in the history, its result is not: the block is rebuilt
        // from the history, so its start is dropped and its end still applies.
        let kept = drop_covered(
            vec![start.clone(), end_tool.clone()],
            std::slice::from_ref(&asked),
        );
        assert_eq!(kinds(&kept), vec!["tool_execution_end"]);
        // The result is in the history too: nothing about the call is replayed.
        let kept = drop_covered(vec![start, end_tool], &[asked, result]);
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn agents_lists_the_session_runs_and_attach_loads_one() {
        let dir = temp_dir("runs");
        let parent = parent_with_run(&dir);
        let rows = earlier_runs(&parent).expect("listed");
        assert_eq!(rows.len(), 1, "one run in this session");
        assert_eq!(rows[0].run_id, "task-1");
        assert_eq!(rows[0].agent_type, "general-purpose");
        assert_eq!(rows[0].description, "Compute a product");
        assert_eq!(rows[0].status, TaskStatus::Done);
        assert_eq!(rows[0].above, None);
        let cwd = Path::new("/work");
        let run = read_run(&parent, cwd, "task-1", None).expect("loaded");
        assert_eq!(run.state, "complete");
        assert_eq!(run.description, "Compute a product");
        assert_eq!(run.messages.len(), 2, "the child's task and its answer");
        assert!(read_run(&parent, cwd, "no-such-run", None).is_err());
        // A run with no transcript yet is attachable only while it is live.
        assert!(read_run(&parent, cwd, "not-started", None).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// How many times the startup header is in the header container.
    fn header_count(mode: &Mode) -> usize {
        let header = as_component(&mode.header);
        mode.header_container
            .borrow()
            .children()
            .iter()
            .filter(|child| Rc::ptr_eq(child, &header))
            .count()
    }

    /// Goes into a run that the task list does not have.
    fn attach(mode: &mut Mode, run: &str) {
        let shown = Some(("general-purpose".to_string(), "Compute".to_string()));
        mode.attach_run_at(run.into(), shown, None, vec![run.into()]);
    }

    /// A run's transcript as its read gives it.
    fn loaded(messages: Vec<AgentMessage>) -> LoadedRun {
        LoadedRun {
            description: "Compute a product".into(),
            state: "complete".into(),
            messages,
        }
    }

    /// A failed attempt with no content, as the provider reports it.
    fn failed_attempt(timestamp: i64) -> AgentMessage {
        AgentMessage::Assistant(AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some("overloaded".into()),
            timestamp,
            ..Default::default()
        })
    }

    #[test]
    fn the_start_header_leaves_the_view_while_a_job_is_attached() {
        let mut mode = test_mode(None);
        assert_eq!(header_count(&mode), 1, "the header shows at start");
        let dir = temp_dir("logo-job");
        let log = dir.join("job-1.log");
        std::fs::write(&log, "hello\n").expect("log");
        let key = format!("shell:attach-logo-{}", std::process::id());
        let other = format!("{key}-2");
        for row in [&key, &other] {
            task_store().upsert_keyed(
                row,
                "sleep 9",
                CreateTaskOptions {
                    source: Some(TaskSource::Shell),
                    key: Some(row.clone()),
                    log_path: Some(log.clone()),
                    ..Default::default()
                },
                TaskPatch {
                    status: Some(TaskStatus::InProgress),
                    ..Default::default()
                },
            );
        }
        mode.attach_job(key.clone());
        assert!(mode.attached_to(&key));
        assert_eq!(header_count(&mode), 0, "no logo above the job's output");
        // Attaching to another row detaches first: still one view, no logo.
        mode.attach_job(other.clone());
        assert!(mode.attached_to(&other));
        assert_eq!(header_count(&mode), 0);
        mode.detach();
        assert_eq!(header_count(&mode), 1, "back in the session, once");
        mode.detach();
        assert_eq!(header_count(&mode), 1, "a detach with nothing attached");
        task_store().remove_keyed(&key);
        task_store().remove_keyed(&other);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_start_header_leaves_the_view_while_a_run_is_attached() {
        let dir = temp_dir("logo-run");
        let mut mode = test_mode(Some(&dir));
        attach(&mut mode, "task-1");
        assert!(mode.attached_to("task-1"));
        assert_eq!(header_count(&mode), 0, "no logo above the run's transcript");
        mode.attach_loaded("task-1".into(), Ok(loaded(vec![user("Compute a product")])));
        assert_eq!(header_count(&mode), 0);
        attach(&mut mode, "task-2");
        assert_eq!(
            header_count(&mode),
            0,
            "moving to another run keeps it hidden"
        );
        mode.detach();
        assert_eq!(header_count(&mode), 1, "back in the session, once");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_run_read_keeps_the_sessions_comms_lost_on_a_reread() {
        let dir = temp_dir("link-lost-on");
        let mut mode = test_mode(Some(&dir));
        mode.comms_lost.set(true);
        attach(&mut mode, "task-1");
        let history = vec![user("Compute a product"), assistant("42")];
        mode.attach_loaded("task-1".into(), Ok(loaded(history.clone())));
        assert!(
            mode.comms_lost.get(),
            "the first read keeps the session's flag"
        );
        // The run settled: the second read resets the transcript view.
        mode.attach_loaded("task-1".into(), Ok(loaded(history)));
        assert!(
            mode.comms_lost.get(),
            "the re-read keeps the session's flag"
        );
        mode.detach();
        assert!(mode.comms_lost.get(), "and so does the detach");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_runs_failed_attempts_do_not_set_the_sessions_comms_lost() {
        let dir = temp_dir("link-lost-off");
        let mut mode = test_mode(Some(&dir));
        assert!(!mode.comms_lost.get());
        attach(&mut mode, "task-1");
        // Two failed attempts in a row: COMMS LOST in the run's transcript.
        let history = vec![
            user("Compute a product"),
            failed_attempt(1),
            failed_attempt(2),
        ];
        mode.attach_loaded("task-1".into(), Ok(loaded(history)));
        assert!(
            !mode.comms_lost.get(),
            "the run's streak does not light the session's COMMS LOST"
        );
        mode.detach();
        assert!(!mode.comms_lost.get());
        let _ = std::fs::remove_dir_all(dir);
    }
}
