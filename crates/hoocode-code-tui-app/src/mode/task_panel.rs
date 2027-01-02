//! The task panel's focus and events: what the app does with what the panel
//! asks for. The panel itself is `hoocode_code_tui_widgets::task_panel`, and
//! its keys are the `app.panel.*` bindings.

use hoocode_code_permissions::PermissionUi as _;
use std::collections::HashMap;
use std::path::PathBuf;

use hoocode_code_subagents::instance::peek_subagent_pool;
use hoocode_code_subagents::run_request::{self, RunRequest};
use hoocode_code_task_store::{task_store, ActionNotifier, RowAction, TaskKind, TaskStatus};
use hoocode_code_tui_keybindings::key_hint_text;
use hoocode_code_tui_widgets::task_list::{Counts, Place, TaskList};
use hoocode_code_tui_widgets::task_panel::PanelEvent;

use crate::end_shift::{EndShiftChoice, EndShiftJobsChoice, ShiftDebrief};

use super::*;

/// Where the quit prompt for running shell jobs stands (T5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuitJobs {
    /// No quit has asked yet, or the last one was cancelled.
    Unasked,
    /// The prompt is on screen.
    Asking,
    /// Answered: the quit goes ahead.
    Decided,
}

/// Where the end-of-shift card stands (M6, spec §6.2): a user-initiated
/// quit (`/quit`, ctrl+c twice, ctrl+d) with nothing running shows the
/// amber card. `enter` ends the shift, `esc` stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndShift {
    /// No quit has asked yet, or the last one was cancelled.
    Unasked,
    /// The card is on screen.
    Asking,
    /// Answered: the quit goes ahead.
    Decided,
}

/// What a quit asks for next: the pure decision behind `ready_to_quit`.
/// A fatal session error (`!user_quit`) always leaves at once, before the
/// running-jobs branch, so a dying session never waits on a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuitNext {
    Exit,
    /// A card is already up: drop this quit, change nothing.
    Wait,
    JobsCard,
    EndShiftCard,
}

fn quit_next(
    quit_jobs: QuitJobs,
    end_shift: EndShift,
    running: usize,
    user_quit: bool,
) -> QuitNext {
    if !user_quit {
        return QuitNext::Exit;
    }
    match quit_jobs {
        QuitJobs::Decided => QuitNext::Exit,
        QuitJobs::Asking => QuitNext::Wait,
        QuitJobs::Unasked => match end_shift {
            EndShift::Decided => QuitNext::Exit,
            EndShift::Asking => QuitNext::Wait,
            EndShift::Unasked => {
                if running > 0 {
                    QuitNext::JobsCard
                } else {
                    QuitNext::EndShiftCard
                }
            }
        },
    }
}

/// The state an end-of-shift answer leaves: `(end_shift, exit_requested,
/// user_quit)`. Staying clears the quit, so a later fatal error leaves at
/// once instead of showing a card.
fn end_shift_answer(choice: EndShiftChoice, user_quit: bool) -> (EndShift, bool, bool) {
    match choice {
        EndShiftChoice::End => (EndShift::Decided, true, user_quit),
        EndShiftChoice::Stay => (EndShift::Unasked, false, false),
    }
}

/// The state a satellites-card answer leaves: `(quit_jobs, exit_requested,
/// user_quit)`. Staying clears the quit, like above.
fn jobs_answer(choice: EndShiftJobsChoice, user_quit: bool) -> (QuitJobs, bool, bool) {
    match choice {
        EndShiftJobsChoice::KillAll | EndShiftJobsChoice::LeaveRunning => {
            (QuitJobs::Decided, true, user_quit)
        }
        EndShiftJobsChoice::Stay => (QuitJobs::Unasked, false, false),
    }
}

/// The quit state a superseding dialog (a clearance taking the slot)
/// leaves: no quit in flight, so quitting again re-asks, and a later
/// fatal error leaves at once instead of finding a card that is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SupersededQuit {
    pub(super) jobs: QuitJobs,
    pub(super) shift: EndShift,
    pub(super) exit: bool,
    pub(super) user: bool,
}

pub(super) fn superseded_quit() -> SupersededQuit {
    SupersededQuit {
        jobs: QuitJobs::Unasked,
        shift: EndShift::Unasked,
        exit: false,
        user: false,
    }
}

/// Whether the panel holds the keyboard but can show nothing to it: hidden,
/// or with no rows left (its rows are removed as they finish). Keys sent
/// to such a panel would be swallowed, so the keyboard goes back.
fn panel_focus_is_stale(focused: bool, shown: bool, has_rows: bool) -> bool {
    focused && !(shown && has_rows)
}

impl Mode {
    /// `app.panel.focus` (ctrl+x g): shows or hides the task panel in this view.
    /// The keyboard stays where it is; a hidden panel gives it back from inside.
    /// A pane that lists only what has ended draws nothing at rest, so it opens
    /// instead. With no rows at all the status line says so.
    pub(super) fn toggle_task_panel(&mut self) {
        if !self.task_panel.borrow_mut().can_focus() {
            self.show_status("No tasks to show.");
            return;
        }
        if self.task_panel.borrow_mut().holds_only_ended() {
            self.open_task_pane();
            return;
        }
        self.task_panel.borrow_mut().toggle_shown();
        self.dirty.set(true);
    }

    /// Opens the pane on its first row, with what has ended. `false` when
    /// there is nothing to list.
    pub(super) fn open_task_pane(&mut self) -> bool {
        if !self.task_panel.borrow_mut().enter_from_above() {
            return false;
        }
        self.tui.set_focus(Some(as_component(&self.task_panel)));
        self.dirty.set(true);
        true
    }

    /// What the pane needs from the app before each frame: the screen's
    /// height, whether the reply goes on, and the task the view is inside.
    pub(super) fn sync_task_panel(&mut self) {
        let busy = self.session.is_streaming() || self.session.is_retrying() || self.prompt_pending;
        {
            let mut panel = self.task_panel.borrow_mut();
            panel.set_screen_rows(self.size.get().1);
            panel.set_reply_open(busy);
        }
        self.refresh_inside();
    }

    /// Reads the last output line of each running shell job, for its row.
    /// Called once a second; the reads are off the UI thread.
    pub(super) fn poll_job_lines(&mut self) {
        if self.job_lines_reading {
            return;
        }
        let jobs: Vec<(u64, PathBuf)> = task_store()
            .list()
            .into_iter()
            .filter(|task| task.kind() == TaskKind::Shell && task.status == TaskStatus::InProgress)
            .filter_map(|task| task.log_path.clone().map(|path| (task.id, path)))
            .collect();
        if jobs.is_empty() {
            return;
        }
        self.job_lines_reading = true;
        self.off_ui_thread(
            move || {
                jobs.into_iter()
                    .filter_map(|(id, path)| {
                        hoocode_code_tool_bash::jobs::last_log_line(&path).map(|line| (id, line))
                    })
                    .collect::<HashMap<u64, String>>()
            },
            AppEvent::JobLines,
        );
    }

    pub(super) fn job_lines_read(&mut self, lines: HashMap<u64, String>) {
        self.job_lines_reading = false;
        self.task_panel.borrow_mut().set_job_lines(lines);
        self.dirty.set(true);
    }

    /// How much runs, at every level below the main chat.
    pub(super) fn running_work(&self) -> Counts {
        self.task_panel.borrow_mut().list().counts(Place::Main)
    }

    /// `ctrl+x` and a number: into the row that has it.
    pub(super) fn go_to_task(&mut self, number: usize) {
        let task = self.task_panel.borrow_mut().task_at(number);
        match task {
            Some(id) => self.open_task(id),
            None => self.show_status(&format!("No task has the number {number}.")),
        }
    }

    /// `19 agents keep running · ctrl+x x stops them`, after the reply was
    /// stopped or while it only waits.
    pub(super) fn agents_keep_running(&self) -> String {
        let counts = self.running_work();
        let (verb, them) = if counts.stoppable() == 1 {
            ("keeps", "it")
        } else {
            ("keep", "them")
        };
        format!(
            "{} {verb} running · {} stops {them}",
            counts.stoppable_words(),
            key_hint_text("app.tasks.stopAll")
        )
    }

    /// `ctrl+x x`: every agent, picture and clip of this session stops, at
    /// every level. Shell jobs go on; each has its own stop.
    pub(super) fn stop_all_agents(&mut self) {
        let counts = self.running_work();
        if counts.stoppable() == 0 {
            self.show_status("No agents to stop.");
            return;
        }
        self.session.agent().abort_background();
        // Agents that no reply waits for any more are the pool's alone.
        self.runtime.spawn(async move {
            if let Some(pool) = peek_subagent_pool() {
                pool.cancel_all();
            }
        });
        self.show_status(&format!("Stopped {}.", counts.stoppable_words()));
    }

    /// Stops one task: `x` twice on its row, or inside it.
    pub(super) fn stop_task(&mut self, task_id: u64) {
        let task = self.task_panel.borrow_mut().list().task(task_id).cloned();
        let Some(task) = task else {
            return;
        };
        match (task.kind(), task.agent) {
            (TaskKind::Subagent, Some(run_id)) => self.cancel_subagent_run(&run_id),
            _ if task.action == Some(RowAction::Abort) => {
                self.perform_task_panel_row(task_id, RowAction::Abort)
            }
            _ => {}
        }
    }

    /// Keeps the prompt's "panel can take Up" flag current: the panel is shown
    /// with rows, and the transcript is not pinned (a pinned view owns the
    /// arrows). `CustomEditor` reads it on each key.
    pub(super) fn refresh_panel_takes_up(&mut self) {
        let takes_up = !self.tui.scroll_pinned() && self.task_panel.borrow_mut().can_take_up();
        self.panel_takes_up.set(takes_up);
    }

    /// Up on the prompt's first line was handed over by the editor
    /// (`Action::PanelUp`). Runs it now, not after the input batch, so the keys
    /// after it in the same batch reach the panel.
    pub(super) fn hand_off_panel_up(&mut self) {
        let queued = {
            let mut actions = self.actions.borrow_mut();
            let at = actions
                .iter()
                .position(|action| matches!(action, Action::PanelUp(_)));
            at.map(|at| actions.remove(at))
        };
        if let Some(Action::PanelUp(data)) = queued {
            self.enter_task_panel_from_prompt(&data);
        }
    }

    /// Returns the keyboard when the panel queued an exit (Down past its last
    /// row, Esc, ctrl+x g) or a typed key during the key just handled, so the
    /// next key of the batch goes to the prompt.
    pub(super) fn return_panel_focus_if_asked(&mut self) {
        let typed = self.task_panel.borrow_mut().take_typed();
        if let Some(text) = typed {
            self.type_into_prompt(&text);
            return;
        }
        let asked = self.task_panel.borrow_mut().take_exit();
        if asked {
            self.leave_task_panel();
        }
    }

    /// A printable key the focused panel does not use: the keyboard goes back
    /// to the prompt and the key is typed there, through the prompt's own
    /// input path so the completion menus see it too.
    fn type_into_prompt(&mut self, text: &str) {
        self.leave_task_panel();
        self.prompt_component().borrow_mut().handle_input(text);
        self.dirty.set(true);
    }

    /// Gives the keyboard back when the panel has it but can no longer show
    /// it: no rows left, or hidden (a view switch). Otherwise the keys would
    /// go to a panel that draws nothing and swallow them.
    pub(super) fn release_stale_panel_focus(&mut self) {
        let stale = {
            let mut panel = self.task_panel.borrow_mut();
            let has_rows = panel.can_focus();
            panel_focus_is_stale(panel.is_focused(), panel.is_shown(), has_rows)
        };
        if stale {
            self.leave_task_panel();
        }
    }

    /// Up on the prompt's first line: the task panel takes the keyboard on its
    /// bottom row. The pinned scroll view owns the arrows, and a hidden or empty
    /// panel has nothing to take them; then the prompt does what Up does
    /// otherwise (the cursor to the line start).
    pub(super) fn enter_task_panel_from_prompt(&mut self, data: &str) {
        let entered = !self.tui.scroll_pinned() && self.task_panel.borrow_mut().enter_from_below();
        if entered {
            self.tui.set_focus(Some(as_component(&self.task_panel)));
            self.dirty.set(true);
            return;
        }
        self.editor.borrow_mut().editor.handle_input(data);
    }

    /// Back to the prompt. `set_focus` also clears the panel's focus state.
    fn leave_task_panel(&mut self) {
        self.tui.set_focus(Some(self.prompt_component()));
        self.dirty.set(true);
    }

    /// Runs the events the panel queued while it had the keyboard. Called
    /// after each input pass, before the queued actions.
    pub(super) fn drain_task_panel_events(&mut self) {
        self.release_stale_panel_focus();
        let events = self.task_panel.borrow_mut().take_events();
        for event in events {
            match event {
                PanelEvent::Open { task_id } => self.open_task(task_id),
                PanelEvent::Perform { task_id, action } => {
                    self.perform_task_panel_row(task_id, action)
                }
                PanelEvent::Cancel { run_id } => self.cancel_subagent_run(&run_id),
                PanelEvent::Exit => self.leave_task_panel(),
                PanelEvent::Type(text) => self.type_into_prompt(&text),
            }
        }
    }

    /// A user-initiated quit (`/quit`, ctrl+c twice, ctrl+d): the loop
    /// asks first (with what still runs, when something does) instead of
    /// leaving at once. Session errors exit without asking.
    pub(super) fn request_user_quit(&mut self) {
        self.exit_requested = true;
        self.user_quit = true;
    }

    /// Whether the event loop ends. A quit while agents, pictures or shell jobs
    /// run asks what becomes of them; one with nothing running shows the
    /// session's totals. A fatal session error leaves at once. Esc keeps the
    /// app open, and the next quit asks again. A quit asked again while a card
    /// is up changes nothing.
    pub(super) fn ready_to_quit(&mut self) -> bool {
        if !self.exit_requested {
            return false;
        }
        match quit_next(
            self.quit_jobs,
            self.end_shift,
            TaskList::read(task_store()).counts(Place::Main).running(),
            self.user_quit,
        ) {
            QuitNext::Exit => true,
            QuitNext::Wait => {
                self.exit_requested = false;
                false
            }
            QuitNext::JobsCard => {
                self.exit_requested = false;
                self.quit_jobs = QuitJobs::Asking;
                self.show_end_shift_jobs();
                false
            }
            QuitNext::EndShiftCard => {
                self.exit_requested = false;
                self.end_shift = EndShift::Asking;
                self.show_end_shift(self.shift_debrief());
                false
            }
        }
    }

    /// The shift's debrief for the end-of-shift card, from the session's
    /// real totals: missions (messages the person typed), steps (tool calls), tokens,
    /// spend. Hits and landings are not tracked, so the card does not claim them.
    fn shift_debrief(&self) -> ShiftDebrief {
        let stats = self.session.get_session_stats();
        ShiftDebrief {
            missions: self.session.typed_messages(),
            steps: stats.tool_calls,
            input_tokens: stats.tokens.input,
            output_tokens: stats.tokens.output,
            cost: stats.cost,
        }
    }

    /// The end-of-shift card's answer. `enter` ends the shift; `esc` stays
    /// (and a later fatal error then leaves at once: staying is not quitting).
    pub(super) fn close_end_shift(&mut self, choice: EndShiftChoice) {
        self.end_shift_card = None;
        self.restore_editor();
        let (end_shift, exit_requested, user_quit) = end_shift_answer(choice, self.user_quit);
        self.end_shift = end_shift;
        self.exit_requested = exit_requested;
        self.user_quit = user_quit;
        self.dirty.set(true);
    }

    /// The answer to the quit question: "stop all" ends every job's process
    /// group before the app exits, "keep shell jobs" leaves them. Agents end
    /// with the app either way. Esc stays in the app (and clears the quit).
    pub(super) fn close_end_shift_jobs(&mut self, choice: EndShiftJobsChoice) {
        self.end_shift_jobs_card = None;
        self.restore_editor();
        if choice == EndShiftJobsChoice::KillAll {
            hoocode_code_tool_bash::jobs::kill_all_jobs();
        }
        let (quit_jobs, exit_requested, user_quit) = jobs_answer(choice, self.user_quit);
        self.quit_jobs = quit_jobs;
        self.exit_requested = exit_requested;
        self.user_quit = user_quit;
        self.dirty.set(true);
    }

    /// Enter on a row with an action (Login), or `x` twice on an Abort row:
    /// the store hands it to the row's producer. Its text goes to the user as
    /// a notice; an error shows in the status line.
    fn perform_task_panel_row(&mut self, task_id: u64, action: RowAction) {
        let notify: ActionNotifier = Arc::new(|message: String| {
            crate::dialog_bridge::TuiPermissionUi.notify(&message);
        });
        if let Err(message) = task_store().perform(task_id, action, notify) {
            self.show_status(&message);
        }
    }

    /// Stops one agent, at whatever level it runs, with all it started.
    fn cancel_subagent_run(&mut self, run_id: &str) {
        // Finding the process that holds the run takes the pool's lock: that,
        // and the write to a child, happen on the tools pool.
        let tx = self.tx.clone();
        let run_id = run_id.to_string();
        self.runtime.spawn(async move {
            if !run_request::send(&run_id, RunRequest::Stop) {
                let _ = tx.send(AppEvent::Status("That agent has already ended.".into()));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_focused_panel_that_cannot_show_gives_the_keyboard_back() {
        // Focus on a panel with rows and shown: it keeps the keyboard.
        assert!(!panel_focus_is_stale(true, true, true));
        // Not focused: nothing to give back.
        assert!(!panel_focus_is_stale(false, false, false));
        // Hidden while focused (a view switch), or emptied while focused.
        assert!(panel_focus_is_stale(true, false, true));
        assert!(panel_focus_is_stale(true, true, false));
    }

    #[test]
    fn fatal_exit_leaves_at_once_with_jobs_running() {
        // No user quit (a fatal session error): exit, jobs or not.
        assert_eq!(
            quit_next(QuitJobs::Unasked, EndShift::Unasked, 2, false),
            QuitNext::Exit
        );
        assert_eq!(
            quit_next(QuitJobs::Unasked, EndShift::Unasked, 0, false),
            QuitNext::Exit
        );
    }

    #[test]
    fn user_quit_asks() {
        assert_eq!(
            quit_next(QuitJobs::Unasked, EndShift::Unasked, 2, true),
            QuitNext::JobsCard
        );
        assert_eq!(
            quit_next(QuitJobs::Unasked, EndShift::Unasked, 0, true),
            QuitNext::EndShiftCard
        );
    }

    #[test]
    fn decided_exits_and_asking_waits() {
        assert_eq!(
            quit_next(QuitJobs::Decided, EndShift::Unasked, 0, true),
            QuitNext::Exit
        );
        assert_eq!(
            quit_next(QuitJobs::Asking, EndShift::Unasked, 0, true),
            QuitNext::Wait
        );
        assert_eq!(
            quit_next(QuitJobs::Unasked, EndShift::Decided, 0, true),
            QuitNext::Exit
        );
        assert_eq!(
            quit_next(QuitJobs::Unasked, EndShift::Asking, 0, true),
            QuitNext::Wait
        );
    }

    #[test]
    fn superseded_quit_leaves_no_card_for_fatal_errors() {
        // Quit card up → clearance arrives and is answered → fatal error:
        // nothing waits, so the error exits at once.
        let cleared = superseded_quit();
        assert_eq!(
            quit_next(cleared.jobs, cleared.shift, 2, cleared.user),
            QuitNext::Exit
        );
        assert!(!cleared.exit);
    }

    #[test]
    fn staying_clears_the_quit() {
        // Jobs-Stay then a fatal exit: no card (user_quit is gone).
        let (jobs, exit, user_quit) = jobs_answer(EndShiftJobsChoice::Stay, true);
        assert_eq!((jobs, exit, user_quit), (QuitJobs::Unasked, false, false));
        assert_eq!(
            quit_next(jobs, EndShift::Unasked, 0, user_quit),
            QuitNext::Exit
        );
        let (shift, exit, user_quit) = end_shift_answer(EndShiftChoice::Stay, true);
        assert_eq!((shift, exit, user_quit), (EndShift::Unasked, false, false));
        // Going ahead keeps the quit.
        assert_eq!(
            jobs_answer(EndShiftJobsChoice::KillAll, true),
            (QuitJobs::Decided, true, true)
        );
        assert_eq!(
            jobs_answer(EndShiftJobsChoice::LeaveRunning, true),
            (QuitJobs::Decided, true, true)
        );
        assert_eq!(
            end_shift_answer(EndShiftChoice::End, true),
            (EndShift::Decided, true, true)
        );
    }
}

#[cfg(test)]
mod typed_key_tests {
    use super::super::test_support::test_mode;
    use hoocode_code_task_store::{task_store, CreateTaskOptions, TaskSource};
    use hoocode_tui_render::Component;

    /// A printable key the focused panel does not use goes back to the prompt
    /// and is typed there, so the keystroke is not lost.
    #[test]
    fn a_typed_key_with_the_panel_focused_returns_to_the_prompt_and_is_typed() {
        let mut mode = test_mode(None);
        task_store().create(
            "row a",
            CreateTaskOptions {
                source: Some(TaskSource::Subagent),
                ..CreateTaskOptions::default()
            },
        );
        mode.enter_task_panel_from_prompt("\x1b[A");
        assert!(
            mode.task_panel.borrow().is_focused(),
            "panel took the keyboard"
        );
        mode.task_panel.borrow_mut().handle_input("q");
        mode.return_panel_focus_if_asked();
        assert!(
            !mode.task_panel.borrow().is_focused(),
            "keyboard back at the prompt"
        );
        assert_eq!(mode.editor.borrow().editor.get_text(), "q");
    }
}
