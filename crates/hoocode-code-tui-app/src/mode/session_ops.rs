//! Session operations: new, resume, fork, clone, name, compact, `/cd`, reload, export and import.

use std::path::{Path, PathBuf};
use std::time::Instant;

use hoocode_agent_types::AgentEvent;
use hoocode_code_agent_session::format::group_digits;
use hoocode_code_agent_session::runtime::{
    format_missing_session_cwd_prompt, ChangeDirectoryResult, RuntimeError,
};
use hoocode_code_agent_session::stats::sum_assistant_usage;
use hoocode_code_agent_session::{
    AgentSessionEvent, ForkPosition, ForkResult, NewSessionRequest, ReplaceResult,
};
use hoocode_code_session::SessionManager;
use hoocode_code_settings::EditorBorder;
use hoocode_code_tui_keybindings::{key_display_text, AppKeybindingsManager};
use hoocode_code_tui_selectors::session_selector::{
    SessionSelectorComponent, SessionSelectorOptions, SubagentRunRef,
};
use hoocode_code_tui_selectors::user_message_selector::{
    UserMessageEvent, UserMessageItem, UserMessageSelectorComponent,
};
use hoocode_code_tui_theme::{set_theme, theme};
use hoocode_code_tui_widgets::dynamic_border::DynamicBorder;
use hoocode_tui_components::{FrameBorderStyle, Spacer, Text};
use hoocode_tui_render::Container;

use crate::input_frame::set_input_frame_border;
use crate::session_picker;

use super::*;

/// What `/session` shows.
struct SessionFacts<'a> {
    name: String,
    branch: Option<String>,
    stats: &'a hoocode_code_agent_session::stats::SessionStats,
    /// The messages the person typed, without what agents reported.
    typed: usize,
    agents: usize,
    agents_ended: usize,
}

/// The facts of a session, a line for each: a name, then the numbers with
/// what they count.
fn session_facts(facts: &SessionFacts<'_>) -> crate::fact_rows::FactRows {
    let count = |n: usize, one: &str, many: &str| {
        let what = if n == 1 { one } else { many };
        format!("{} {what}", group_digits(n as u64))
    };
    let stats = facts.stats;
    let file = match &stats.session_file {
        Some(file) => crate::resource_display::format_display_path(file),
        None => "not saved".to_string(),
    };
    let mut tokens = format!("{} in", group_digits(stats.tokens.input));
    let cached = stats.tokens.cache_read + stats.tokens.cache_write;
    if cached > 0 {
        tokens.push_str(&format!(", {} from the cache", group_digits(cached)));
    }
    tokens.push_str(&format!(", {} out", group_digits(stats.tokens.output)));
    let mut lines = vec![("File", file)];
    if let Some(branch) = &facts.branch {
        lines.push(("Branch", branch.clone()));
    }
    let replies = count(stats.assistant_messages, "reply", "replies");
    let calls = count(stats.tool_calls, "tool call", "tool calls");
    lines.push((
        "Messages",
        format!("{} from you, {replies}, {calls}", facts.typed),
    ));
    lines.push(("Tokens", tokens));
    if stats.cost > 0.0 {
        lines.push(("Cost", format!("${:.4}", stats.cost)));
    }
    if facts.agents > 0 {
        let runs = count(facts.agents, "run", "runs");
        lines.push(("Agents", format!("{runs}, {} finished", facts.agents_ended)));
    }
    lines.push(("Id", stats.session_id.clone()));
    crate::fact_rows::FactRows::new("Session", &facts.name, lines)
}

impl Mode {
    pub(super) fn subscribe(&mut self) -> hoocode_code_agent_session::SessionSubscription {
        let tx = self.tx.clone();
        let session = self.session.clone();
        self.session.subscribe(move |event| {
            let anchor =
                matches!(event, AgentSessionEvent::Agent(AgentEvent::AgentStart)).then(|| {
                    let totals = sum_assistant_usage(session.session_manager().entries());
                    (totals, Instant::now())
                });
            let _ = tx.send(AppEvent::Session(Box::new(event.clone()), anchor));
        })
    }

    /// `showUserMessageSelector`: `/fork` picks a user message; the branch
    /// before it becomes a new session and its text returns to the prompt.
    pub(super) fn show_user_message_selector(&mut self) {
        let messages = self.session.get_user_messages_for_forking();
        let Some(last) = messages.last() else {
            self.show_status("No messages to fork from");
            return;
        };
        let initial = last.entry_id.clone();
        let items = messages
            .into_iter()
            .map(|m| UserMessageItem {
                id: m.entry_id,
                text: m.text,
                timestamp: None,
            })
            .collect();
        let selector = handle(UserMessageSelectorComponent::new(items, Some(&initial)));
        self.set_picker(
            ActivePicker::Fork(selector.clone()),
            as_component(&selector),
        );
    }

    pub(super) fn poll_fork_selector(&mut self) {
        let Some(ActivePicker::Fork(selector)) = &self.picker else {
            return;
        };
        let Some(event) = selector
            .borrow_mut()
            .poll(Instant::now())
            .into_iter()
            .next()
        else {
            return;
        };
        self.picker = None;
        self.restore_editor();
        if let UserMessageEvent::Select(entry_id) = event {
            self.fork_session(&entry_id, ForkPosition::Before);
        }
    }

    /// `runtimeHost.fork`, then the new session's transcript. `Before` puts
    /// the forked message's text back in the prompt (`/fork`); `At` copies
    /// the branch whole (`/clone`).
    fn fork_session(&mut self, entry_id: &str, position: ForkPosition) {
        let Some(runtime) = self.take_session_runtime("Forking") else {
            return;
        };
        let entry_id = entry_id.to_string();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let mut runtime = runtime;
            let result = runtime.fork(&entry_id, position).await;
            let _ = tx.send(AppEvent::SessionOp(Box::new(SessionOpDone {
                runtime: Some(runtime),
                outcome: SessionOutcome::Fork { position, result },
            })));
        });
    }

    /// The fork ended: the new session's transcript, or the error.
    pub(super) fn finish_fork(
        &mut self,
        position: ForkPosition,
        result: Result<ForkResult, RuntimeError>,
    ) {
        match result {
            Ok(result) if result.cancelled => self.dirty.set(true),
            Ok(result) => {
                self.rebind_current_session();
                self.render_current_session_state();
                self.editor
                    .borrow_mut()
                    .editor
                    .set_text(result.selected_text.as_deref().unwrap_or(""));
                self.show_status(if position == ForkPosition::At {
                    "Cloned to new session"
                } else {
                    "Forked to new session"
                });
            }
            Err(error) => self.show_error(&error.to_string()),
        }
    }

    /// `handleClone`: the whole current branch into a new session.
    pub(super) fn handle_clone_command(&mut self) {
        let leaf = self.session.session_manager().leaf_id().map(str::to_string);
        match leaf {
            Some(leaf) => self.fork_session(&leaf, ForkPosition::At),
            None => self.show_status("Nothing to clone yet"),
        }
    }

    /// `handleChangeDirectory`: `/cd [path|~|-]` moves the runtime to a new
    /// session in the target directory.
    pub(super) fn handle_change_directory(&mut self, text: &str) {
        let raw = text.strip_prefix("/cd").unwrap_or(text).trim();
        let previous_cwd = self.session.cwd().to_path_buf();
        let home = hoocode_home::home_dir();
        let target = if raw.is_empty() || raw == "~" {
            let Some(home) = home else {
                self.show_warning("No home directory to change to");
                return;
            };
            home
        } else if raw == "-" {
            let Some(previous) = self.previous_cwd.borrow().clone() else {
                self.show_warning("No previous directory to return to");
                return;
            };
            previous
        } else {
            let expanded = match raw.strip_prefix("~/") {
                Some(rest) => {
                    let Some(home) = &home else {
                        self.show_warning("No home directory to change to");
                        return;
                    };
                    home.join(rest)
                }
                None => PathBuf::from(raw),
            };
            resolve_path(&previous_cwd, &expanded)
        };
        if resolve_path(Path::new("/"), &target) == resolve_path(Path::new("/"), &previous_cwd) {
            self.show_status(&format!("Already in {}", target.display()));
            return;
        }

        let Some(runtime) = self.take_session_runtime("Changing directory") else {
            return;
        };
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let mut runtime = runtime;
            let result = runtime.change_directory(&target).await;
            let _ = tx.send(AppEvent::SessionOp(Box::new(SessionOpDone {
                runtime: Some(runtime),
                outcome: SessionOutcome::ChangeDirectory {
                    target,
                    previous_cwd,
                    result,
                },
            })));
        });
    }

    /// The `/cd` that ran off the UI thread ended.
    pub(super) fn finish_change_directory(
        &mut self,
        target: PathBuf,
        previous_cwd: PathBuf,
        result: Result<ChangeDirectoryResult, RuntimeError>,
    ) {
        match result {
            Ok(result) if result.cancelled => {}
            Ok(result) => {
                *self.previous_cwd.borrow_mut() = Some(previous_cwd.clone());
                self.rebind_current_session();
                self.render_current_session_state();
                let t = theme();
                let line = format!(
                    "{} {} {}\n{}",
                    t.fg("success", "●"),
                    t.bold("Working directory"),
                    t.fg("muted", &result.cwd.to_string_lossy()),
                    t.fg(
                        "dim",
                        &format!(
                            "New session started here. {} reopens the session you left in {}.",
                            key_display_text("app.session.resume"),
                            previous_cwd.display()
                        )
                    )
                );
                self.add_to_chat(as_component(&handle(Spacer::new(1))));
                self.add_to_chat(as_component(&handle(Text::new(line, 1, 0))));
            }
            Err(RuntimeError::ChangeDirectory { message, .. }) => self.show_error(&message),
            Err(error) => {
                // `handleFatalRuntimeError`.
                self.show_error(&format!(
                    "Failed to change directory to {}: {error}",
                    target.display()
                ));
                self.exit_requested = true;
            }
        }
        self.dirty.set(true);
    }

    /// `handleReloadCommand`: re-read keybindings, settings, resources and
    /// themes, then replay the transcript with the listing below it.
    pub(super) fn handle_reload_command(&mut self) {
        if self.session.is_streaming() {
            self.show_warning("Wait for the current response to finish before reloading.");
            return;
        }
        if self.session.is_compacting() {
            self.show_warning("Wait for compaction to finish before reloading.");
            return;
        }
        if !self.session_op_free() {
            return;
        }
        let t = theme();
        let mut reload_box = Container::new();
        reload_box.add_child(as_component(&handle(DynamicBorder::new(Some(Box::new(
            |s: &str| theme().fg("border", s),
        ))))));
        reload_box.add_child(as_component(&handle(Text::new(
            t.fg("muted", "Reloading keybindings, skills, prompts, themes…"),
            1,
            0,
        ))));
        reload_box.add_child(as_component(&handle(DynamicBorder::new(Some(Box::new(
            |s: &str| theme().fg("border", s),
        ))))));
        self.show_in_editor_slot(as_component(&handle(reload_box)));
        self.tui.request_render(true);

        // The box above is the loader.
        self.mark_session_op("Reloading");
        let session = self.session.clone();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            session.reload().await;
            let _ = tx.send(AppEvent::SessionOp(Box::new(SessionOpDone {
                runtime: None,
                outcome: SessionOutcome::Reload,
            })));
        });
    }

    /// The `/reload` that ran off the UI thread ended: replay the transcript.
    pub(super) fn finish_reload(&mut self) {
        // An edited project `mcp.json` is a new list to trust.
        self.ask_mcp_trust();
        self.apply_runtime_settings();
        self.apply_session_theme();
        self.setup_autocomplete_provider();
        self.reset_transcript_view();
        // From the session file, as the pin replays it: messages recorded
        // only there (a `/subagent` answer) show too.
        let messages = self.session.session_manager().build_context().messages;
        self.render_session_context(&messages, false);
        self.restore_editor();
        // Below the replayed transcript: /reload is asked for to see what
        // just loaded.
        self.render_resources();
        self.show_plugin_notices();
        self.update_available_provider_count();
        if let Some(error) = self.session.model_registry().error() {
            self.show_error(&format!("models.json error: {error}"));
        }
        self.show_keybinding_problems();
        self.show_status("Reloaded keybindings, skills, prompts, themes");
    }

    /// `handleExport`: `/export <path.jsonl>` writes the branch as JSONL.
    /// The HTML export (every other path) is export-html, owned by 12.7.
    pub(super) fn handle_export_command(&mut self, text: &str) {
        let output = command_path_argument(text, "/export");
        match output.as_deref() {
            Some(path) if path.ends_with(".jsonl") => {
                match self.session.export_to_jsonl(Some(Path::new(path))) {
                    Ok(file) => {
                        self.show_answer("Session exported", &file.display().to_string())
                    }
                    Err(error) => {
                        self.show_error(&format!("Failed to export session: {error}"))
                    }
                }
            }
            _ => self.show_error(
                "Failed to export session: HTML export is not available yet; use /export <file.jsonl>",
            ),
        }
    }

    /// `handleImport`: `/import <path.jsonl>` replaces the session, after a
    /// confirm.
    pub(super) fn handle_import_command(&mut self, text: &str) {
        let Some(input) = command_path_argument(text, "/import") else {
            let t = theme();
            self.add_to_chat(as_component(&handle(Spacer::new(1))));
            self.add_to_chat(as_component(&handle(Text::new(
                t.fg("dim", "Usage: /import <path.jsonl>"),
                1,
                0,
            ))));
            return;
        };
        let title = format!("Import session\nReplace current session with {input}?");
        self.ask_import(&title, input, None);
    }

    /// The `/import` confirm, or the confirm for a stored cwd that is gone, answered.
    pub(super) fn import_answered(
        &mut self,
        input: String,
        cwd_fallback: Option<String>,
        choice: Option<String>,
    ) {
        if choice.as_deref() == Some("Yes") {
            self.import_session(input, cwd_fallback);
        } else {
            self.show_status("Import cancelled");
        }
    }

    /// Asks the import confirm; the answer comes back as `import_answered`.
    fn ask_import(&mut self, title: &str, input: String, cwd_fallback: Option<String>) {
        let answer = self.answer_to(move |choice| AppEvent::ImportAnswer {
            input,
            cwd_fallback,
            choice,
        });
        self.show_dialog_selector(title, vec!["Yes".into(), "No".into()], answer);
    }

    /// `runtimeHost.importFromJsonl`; a stored cwd that is gone asks first.
    fn import_session(&mut self, input: String, cwd_override: Option<String>) {
        let overridden = cwd_override.is_some();
        let Some(runtime) = self.take_session_runtime("Importing session") else {
            return;
        };
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let mut runtime = runtime;
            let result = runtime
                .import_from_jsonl(Path::new(&input), cwd_override)
                .await;
            let _ = tx.send(AppEvent::SessionOp(Box::new(SessionOpDone {
                runtime: Some(runtime),
                outcome: SessionOutcome::Import {
                    input,
                    overridden,
                    result,
                },
            })));
        });
    }

    /// The import ended: the session is replaced, or a missing cwd asks first.
    pub(super) fn finish_import(
        &mut self,
        input: String,
        overridden: bool,
        result: Result<ReplaceResult, RuntimeError>,
    ) {
        match result {
            Ok(result) if result.cancelled => self.show_status("Import cancelled"),
            Ok(_) => {
                self.rebind_current_session();
                self.render_current_session_state();
                self.show_answer("Session imported", &input);
            }
            Err(RuntimeError::MissingSessionCwd(issue)) if !overridden => {
                let title = format!(
                    "Session cwd not found\n{}",
                    format_missing_session_cwd_prompt(&issue)
                );
                self.ask_import(&title, input, Some(issue.fallback_cwd));
            }
            Err(error @ RuntimeError::ImportFileNotFound(_)) => {
                self.show_error(&format!("Failed to import session: {error}"))
            }
            Err(error) => {
                // `handleFatalRuntimeError`.
                self.show_error(&format!("Failed to import session: {error}"));
                self.exit_requested = true;
            }
        }
        self.dirty.set(true);
    }

    /// `handleName`.
    pub(super) fn handle_name_command(&mut self, text: &str) {
        let name = text.strip_prefix("/name").unwrap_or("").trim();
        let t = theme();
        if name.is_empty() {
            let label = if self.session.session_name().is_some() {
                "Session name"
            } else {
                "Session name (auto)"
            };
            let line = format!(
                "{} · {} · {}",
                t.fg("dim", label),
                self.session.display_name(),
                t.fg("dim", "/name <name>")
            );
            self.add_to_chat(as_component(&handle(Spacer::new(1))));
            self.add_to_chat(as_component(&handle(Text::new(line, 1, 0))));
            return;
        }
        self.session.set_session_name(name);
        let name = self.session.display_name();
        self.show_answer(&format!("This session is now called {name}"), "");
    }

    /// `handleSession`: the session's facts in the transcript.
    pub(super) fn handle_session_command(&mut self) {
        let stats = self.session.get_session_stats();
        let session = self.session.session_id();
        let agents = hoocode_code_subagents::inbox::subagent_inbox().list_in(Some(&session));
        let info = session_facts(&SessionFacts {
            name: self.session.display_name(),
            branch: self
                .session
                .session_manager()
                .session_branch()
                .map(str::to_string),
            stats: &stats,
            typed: self.session.typed_messages(),
            agents: agents.len(),
            agents_ended: agents.iter().filter(|run| run.ended_at.is_some()).count(),
        });
        self.add_to_chat(as_component(&handle(Spacer::new(1))));
        self.add_to_chat(as_component(&handle(info)));
    }

    /// `handleClear` (`/new`): a fresh session in the same directory.
    pub(super) fn handle_new_command(&mut self) {
        self.start_new_session(true, None);
    }

    /// A fresh session in the same directory, run on the runtime. `announce`
    /// adds the "New session started" line; `follow_up` is sent to the new
    /// session instead (a command's `newSession({ withSession })`).
    pub(super) fn start_new_session(&mut self, announce: bool, follow_up: Option<String>) {
        let Some(runtime) = self.take_session_runtime("Starting a new session") else {
            return;
        };
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let mut runtime = runtime;
            let result = runtime.new_session(NewSessionRequest::default()).await;
            let _ = tx.send(AppEvent::SessionOp(Box::new(SessionOpDone {
                runtime: Some(runtime),
                outcome: SessionOutcome::New {
                    announce,
                    follow_up,
                    result,
                },
            })));
        });
    }

    /// The new session is ready (or was not made).
    pub(super) fn finish_new_session(
        &mut self,
        announce: bool,
        follow_up: Option<String>,
        result: Result<ReplaceResult, RuntimeError>,
    ) {
        match result {
            Ok(result) if result.cancelled => {}
            Ok(_) => {
                self.rebind_current_session();
                self.render_current_session_state();
                if let Some(text) = follow_up {
                    self.send_user_follow_up(text);
                }
                if announce {
                    self.add_to_chat(as_component(&handle(Spacer::new(1))));
                    let line = format!(
                        "{} {}",
                        theme().fg("success", "●"),
                        theme().bold("New session started")
                    );
                    self.add_to_chat(as_component(&handle(Text::new(line, 1, 0))));
                }
            }
            Err(error) => {
                // `handleFatalRuntimeError`.
                self.show_error(&format!("Failed to create session: {error}"));
                self.exit_requested = true;
            }
        }
    }

    /// `handleCompactCommand`: the session reports the outcome through its
    /// compaction events.
    pub(super) fn handle_compact_command(&mut self, instructions: Option<String>) {
        self.stop_working_loader();
        // The missions this compaction folds, for the JETTISONED row's file
        // record (M8e6): read before the reset drops the transcript's ranges.
        let mission_range = self.transcript.jettisoned_range();
        let session = self.session.clone();
        self.runtime.spawn(async move {
            let _ = session
                .compact(instructions.as_deref(), mission_range)
                .await;
        });
    }

    /// `showSessionSelector`: the session picker in the editor's slot.
    pub(super) fn show_session_selector(&mut self) {
        if self.session_runtime.is_none() || matches!(self.picker, Some(ActivePicker::Session(_))) {
            return;
        }
        let (session_dir, current_file) = {
            let manager = self.session.session_manager();
            let dir = manager.session_dir().to_path_buf();
            let dir = if dir.as_os_str().is_empty() {
                hoocode_code_session::default_session_dir(manager.cwd())
            } else {
                dir
            };
            (dir, manager.session_file().map(Path::to_path_buf))
        };
        let on_select = self.actions.clone();
        let on_cancel = self.actions.clone();
        let on_resume = self.actions.clone();
        let selector = handle(SessionSelectorComponent::new(
            session_picker::current_sessions_loader(session_dir),
            session_picker::all_sessions_loader(),
            Box::new(move |path| {
                on_select
                    .borrow_mut()
                    .push(Action::SessionSelectorDone(Some(path)))
            }),
            Box::new(move || {
                on_cancel
                    .borrow_mut()
                    .push(Action::SessionSelectorDone(None))
            }),
            SessionSelectorOptions {
                rename_session: Some(Box::new({
                    let session = self.session.clone();
                    let notices = self.actions.clone();
                    let current = current_file.clone();
                    move |path: &Path, next: &str| {
                        let next = next.trim();
                        if next.is_empty() {
                            return Ok(());
                        }
                        // The current session is renamed through the session itself.
                        if current.as_deref() == Some(path) {
                            session.set_session_name(next);
                            return Ok(());
                        }
                        rename_session_file(path, next).inspect_err(|message| {
                            notices.borrow_mut().push(Action::Notice(message.clone()));
                        })
                    }
                })),
                show_rename_hint: Some(true),
                keybindings: None,
                resume_subagent: Some(Box::new(move |run: SubagentRunRef| {
                    on_resume.borrow_mut().push(Action::SubagentResume(run))
                })),
            },
            current_file.as_deref(),
        ));
        self.set_picker(
            ActivePicker::Session(selector.clone()),
            as_component(&selector),
        );
    }

    pub(super) fn close_session_selector(&mut self) {
        if !matches!(self.picker, Some(ActivePicker::Session(_))) {
            return;
        }
        self.picker = None;
        {
            let mut container = self.editor_container.borrow_mut();
            container.clear();
            container.add_child(self.prompt_component());
        }
        self.tui.set_focus(Some(self.prompt_component()));
        self.dirty.set(true);
    }

    /// `handleResumeSession`: swap to `path`; a stored cwd that is gone asks
    /// first (`promptForMissingSessionCwd`).
    pub(super) fn handle_resume_session(&mut self, path: PathBuf, cwd_override: Option<String>) {
        // The follow view's leave goes through here with its own file: it must take the lock.
        if self.follow.is_none() && self.session.owns_session_file(&path) {
            self.show_status("Already in this session.");
            return;
        }
        let overridden = cwd_override.is_some();
        let Some(runtime) = self.take_session_runtime("Resuming session") else {
            return;
        };
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let mut runtime = runtime;
            let result = runtime.switch_session(&path, cwd_override).await;
            let _ = tx.send(AppEvent::SessionOp(Box::new(SessionOpDone {
                runtime: Some(runtime),
                outcome: SessionOutcome::Switch {
                    path,
                    overridden,
                    result,
                },
            })));
        });
    }

    /// The resume ended: the session is swapped, or a stored cwd asks first.
    pub(super) fn finish_switch(
        &mut self,
        path: PathBuf,
        overridden: bool,
        result: Result<ReplaceResult, RuntimeError>,
    ) {
        match result {
            Ok(result) if result.cancelled => {}
            Ok(_) => {
                // The follow view's session was held by a process that has ended now.
                let ended = self.follow.as_ref().map(|follow| follow.pid);
                self.rebind_current_session();
                self.render_current_session_state();
                match ended {
                    Some(pid) => self.show_status(&follow::follow_ended_text(pid)),
                    None => self.show_status(if overridden {
                        "Resumed session in current cwd"
                    } else {
                        "Resumed session"
                    }),
                }
                self.check_parked_call();
            }
            Err(RuntimeError::MissingSessionCwd(issue)) if !overridden => {
                let title = format!(
                    "Session cwd not found\n{}",
                    format_missing_session_cwd_prompt(&issue)
                );
                let answer = self.answer_to(move |choice| AppEvent::ResumeAnswer {
                    path,
                    fallback: issue.fallback_cwd,
                    choice,
                });
                self.show_dialog_selector(&title, vec!["Yes".into(), "No".into()], answer);
            }
            // SA-12: the session is in use elsewhere; the current one stays.
            // The follow view stays: the lock is still held, so it keeps following.
            Err(error @ RuntimeError::SessionInUse(_)) => {
                if let Some(follow) = self.follow.as_mut() {
                    follow.leaving = false;
                }
                self.show_error(&error.to_string());
            }
            Err(error) => {
                // `handleFatalRuntimeError`.
                self.show_error(&format!("Failed to resume session: {error}"));
                self.exit_requested = true;
            }
        }
    }

    /// The missing-cwd confirm answered: resume in the fallback cwd, or not.
    pub(super) fn resume_answered(
        &mut self,
        path: PathBuf,
        fallback: String,
        choice: Option<String>,
    ) {
        if choice.as_deref() == Some("Yes") {
            self.handle_resume_session(path, Some(fallback));
        } else {
            self.show_status("Resume cancelled");
        }
    }

    /// The old session's fires that never got sent are dropped, visibly.
    pub(super) fn drop_scheduled_backlog(&mut self) {
        let dropped = std::mem::take(&mut self.scheduled_backlog).len();
        if dropped > 0 {
            self.show_warning(&format!(
                "{dropped} scheduled prompt(s) dropped by the session switch"
            ));
        }
    }

    /// `rebindCurrentSession`: point the mode at the runtime's session.
    pub(super) fn rebind_current_session(&mut self) {
        // Whatever session this is now, it is not the one the view followed.
        self.follow = None;
        let Some(runtime) = &self.session_runtime else {
            return;
        };
        // The queue belonged to the old session: its scheduled prompts will not run.
        self.scheduled_runs
            .drop_waiting(task_store(), &chrono::Local::now());
        // The old session's retry backoff ends now, not after a sleep on a
        // session nobody listens to; its streak is cleared with the notice.
        self.session.abort_retry();
        self.subscription = None;
        self.session = runtime.session().clone();
        self.drop_scheduled_backlog();
        self.install_interrupt_hook();
        self.transcript.clear_retry();
        self.transient.borrow_mut().set_retry_notice(None);
        // The status line reads the new session on the next pass.
        self.dirty.set(true);
        self.footer_data.set_cwd(self.session.cwd());
        self.subscription = Some(self.subscribe());
        self.update_terminal_title();
        self.setup_autocomplete_provider();
        self.update_available_provider_count();
        self.apply_runtime_settings();
        self.apply_session_theme();
    }

    /// `applySessionTheme`: load the theme the settings name.
    fn apply_session_theme(&mut self) {
        let theme_name = self.session.settings().theme();
        if let Some(name) = theme_name {
            if let Err(error) = set_theme(&name, true) {
                self.show_error(&format!(
                    "Theme \"{name}\" did not load: {error}. Kept the current theme."
                ));
            }
        }
        self.tui.invalidate();
        self.dirty.set(true);
    }

    /// `applyRuntimeSettings`: push the current settings and session onto
    /// the screen (keybindings, editor, cursor). Startup, a session swap and
    /// /reload all rebuild these from disk, so they repaint alike.
    fn apply_runtime_settings(&mut self) {
        let keybindings = AppKeybindingsManager::create(None);
        keybindings.install();
        self.leader = super::leader::LeaderState::new(&keybindings);
        self.keybinding_problems = super::keymap_notices::problem_lines(&keybindings);
        let settings = self.session.settings();
        let (show_hardware_cursor, clear_on_shrink, hide_thinking_block) = (
            settings.show_hardware_cursor(),
            settings.clear_on_shrink(),
            settings.hide_thinking_block(),
        );
        let (border, padding_x, autocomplete_max_visible) = (
            match settings.editor_border() {
                EditorBorder::Box => FrameBorderStyle::Box,
                EditorBorder::Rule => FrameBorderStyle::Rule,
            },
            settings.editor_padding_x() as usize,
            settings.autocomplete_max_visible() as usize,
        );
        drop(settings);
        self.footer_data.set_cwd(self.session.cwd());
        let skip = hoocode_code_modes::config::skip_permissions(
            &hoocode_code_modes::config::read_merged_config(self.session.cwd()),
        );
        self.footer_data.set_skip_permissions(skip);
        self.footer_data.set_subagent_enabled(
            self.session
                .get_active_tool_names()
                .iter()
                .any(|t| t == "Agent"),
        );
        // `ctx.ui.setMode` from the mode system's `session_start`.
        if let Some(mode) = self.session.extensions().active_mode() {
            self.footer_data.set_active_mode(&mode);
        }
        self.hide_thinking_block = hide_thinking_block;
        self.tui.set_show_hardware_cursor(show_hardware_cursor);
        self.tui.set_clear_on_shrink(clear_on_shrink);
        set_input_frame_border(border);
        {
            let mut editor = self.editor.borrow_mut();
            // The prompt row draws no border. The `editorBorder` setting
            // rules the dialogs (`InputFrame`); the prompt stays borderless.
            editor.editor.set_padding_x(padding_x);
            editor
                .editor
                .set_autocomplete_max_visible(autocomplete_max_visible);
        }
        self.dirty.set(true);
    }
}

/// Renames the session file at `path` (a session this process does not own).
/// Refused with the in-use notice when another process holds the file.
fn rename_session_file(path: &Path, next: &str) -> Result<(), String> {
    let mut manager = SessionManager::open(path, None, None);
    if let Some(pid) = manager.lock_held_by() {
        return Err(match pid {
            0 => "Session is in use by another process.".to_string(),
            pid => format!("Session is in use by process {pid}."),
        });
    }
    manager.append_session_info(Some(next), None);
    Ok(())
}

#[cfg(test)]
mod rename_tests {
    use super::*;
    use hoocode_code_session::SessionLock;

    #[test]
    fn renaming_a_session_another_process_holds_is_refused() {
        let dir = std::env::temp_dir().join(format!(
            "rename-held-{}-{}",
            std::process::id(),
            hoocode_code_session::create_session_id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("held.jsonl");
        std::fs::write(&file, "{}\n").expect("session file");
        let held = SessionLock::acquire(&file).expect("lock");

        let err = rename_session_file(&file, "New name").expect_err("refused");
        assert_eq!(
            err,
            format!("Session is in use by process {}.", std::process::id())
        );
        drop(held);

        assert!(rename_session_file(&file, "New name").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
