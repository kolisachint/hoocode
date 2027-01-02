//! The blocks of the transcript that open in place, and the pinned view's
//! focus on one of them. One path for all of it: a click on a header row or
//! a fold line, `ctrl+x u` (focus the newest block and pin the view), `{`
//! and `}` (move the focus), `enter` (toggle the focused block), `y` (copy
//! its raw text), and `ctrl+x o` (open or close them all). `esc` clears the
//! focus. `q` and `End` clear the focus and go back to live. Any other
//! typed key clears the focus and types at the prompt.
//!
//! Every path reads the same list (`chat_folds`: each chat child offers its
//! blocks through `Component::fold_host`) and writes the block's own
//! expanded flag through `FoldHost::set_fold_expanded`, so a click, `enter`
//! and `ctrl+x o` always agree. A tool chain offers its tool rows and the
//! thinking traces above them. Other chat children offer their own block.
//!
//! The scroll view queues the pinned keys as [`FocusIntent`]s (it owns no
//! blocks); the mode drains them here, where the chat, the session and the
//! clipboard live. The expanded state lives on each block, not here.

use hoocode_agent_types::AgentMessage;
use hoocode_ai_types::Content;
use hoocode_code_media::clipboard::{copy_to_clipboard, SystemClipboardHost};
use hoocode_tui_render::Fold;

use super::super::*;
use crate::scroll_view::{
    capture_top, chat_folds, find_fold, fold_at, fold_buffer_row, reanchor_top, set_fold_held,
    toggle_all_plan, FocusIntent, FoldHit, FoldRef,
};

/// What focusing the newest block pins: the tail, so the block is on screen.
fn pin_to_tail(mode: &mut Mode) {
    mode.tui.scroll_to_row(i64::MAX, None);
}

/// The blocks of the transcript that open in place, in order. A thinking
/// trace hidden by `ctrl+x b` is not one, so the walk skips it.
fn focus_folds(mode: &Mode) -> Vec<FoldRef> {
    chat_folds(&mode.transcript.chat, mode.tui.transcript_width())
}

/// Scroll the focused block's header into view, from the last layout. A
/// row already comfortably in view stays where it is. Nothing when the
/// layout is not ready yet.
fn scroll_fold_into_view(mode: &mut Mode, id: &str) {
    let row = fold_buffer_row(
        &mode.tui,
        &mode.transcript.chat,
        mode.scroll_body.as_ref(),
        id,
    );
    if let Some(row) = row {
        mode.tui.scroll_to_row(row.max(0), None);
    }
}

/// Push the transcript focus into every chat child that holds blocks, so
/// the focused header draws the `›` gutter and the selection fill. Runs
/// from `set_focus` and after every key (esc, q and End clear the shared
/// state from the scroll view). A child takes a new render stamp only when
/// its focus changes.
fn sync_fold_focus(mode: &mut Mode) {
    let focused = mode.focus.borrow().focused_call().map(str::to_string);
    let children = mode.transcript.chat.borrow().children().clone();
    for child in children {
        if let Ok(mut component) = child.try_borrow_mut() {
            if let Some(host) = component.fold_host_mut() {
                host.set_fold_focus(focused.as_deref());
            }
        }
    }
}

/// Focus the block `id`: remember it and show its header. The pinned hint
/// row (`enter open · y copy · { } move · esc clear`) teaches the keys.
fn set_focus(mode: &mut Mode, id: &str) {
    mode.focus.borrow_mut().focus(id);
    let has_file = mode.saved_file_of(id).is_some();
    mode.focus.borrow_mut().set_has_file(has_file);
    if !mode.tui.scroll_pinned() {
        pin_to_tail(mode);
    } else {
        scroll_fold_into_view(mode, id);
    }
    sync_fold_focus(mode);
    mode.dirty.set(true);
}

/// Where `{`/`}` lands from `current` among `count` blocks: the next index,
/// or which end is already focused (named instead of re-focusing).
fn step_target(count: usize, current: Option<usize>, next: bool) -> Result<usize, &'static str> {
    if count == 0 {
        return Err(NO_BLOCKS);
    }
    match current {
        Some(i) if next && i + 1 >= count => Err("Already on the newest block."),
        Some(i) if !next && i == 0 => Err("Already on the oldest block."),
        Some(i) if next => Ok((i + 1).min(count - 1)),
        Some(i) => Ok(i.saturating_sub(1)),
        None => Ok(if next { 0 } else { count - 1 }),
    }
}

/// What the focus keys say when the transcript has no block to focus.
const NO_BLOCKS: &str = "No blocks to focus yet.";

/// What a click or `enter` says on a block that cannot open, so it never
/// looks like the key did nothing.
fn cannot_open_notice(fold: &Fold) -> String {
    if fold.label == "TodoWrite" {
        return "TodoWrite: the plan is in the task panel.".to_string();
    }
    format!("{}: no output to show.", fold.label)
}

impl Mode {
    /// Run the transcript keys the pinned view queued, in order.
    pub(crate) fn drain_focus_intents(&mut self) {
        let intents = self.scroll_view.borrow_mut().take_focus_intents();
        for intent in intents {
            match intent {
                FocusIntent::Previous => self.focus_step(false),
                FocusIntent::Next => self.focus_step(true),
                FocusIntent::Toggle => self.toggle_focused(),
                FocusIntent::Copy => self.copy_focused(),
                FocusIntent::OpenFile => self.open_focused_file(),
            }
        }
        sync_fold_focus(self);
    }

    /// Focus the next or previous block; the ends say so instead of
    /// re-focusing. With no blocks, say so instead of moving.
    fn focus_step(&mut self, next: bool) {
        let folds = focus_folds(self);
        let current = self.focus.borrow().focused_call().map(str::to_string);
        let index = current.and_then(|id| folds.iter().position(|found| found.fold.id == id));
        match step_target(folds.len(), index, next) {
            Ok(at) => {
                let id = folds[at].fold.id.clone();
                set_focus(self, &id);
            }
            Err(ends) => self.show_status(ends),
        }
    }

    /// `ctrl+x u`: focus the newest block and pin the view.
    pub(crate) fn focus_newest_and_pin(&mut self) {
        match focus_folds(self).pop() {
            Some(found) => set_focus(self, &found.fold.id),
            None => self.show_status(NO_BLOCKS),
        }
    }

    /// The focused block, if the transcript still holds it. A stale id (a
    /// retry took its chain out) clears the focus instead.
    fn focused_fold(&mut self) -> Option<FoldRef> {
        let id = self.focus.borrow().focused_call().map(str::to_string)?;
        let found = find_fold(&self.transcript.chat, self.tui.transcript_width(), &id);
        if found.is_none() {
            self.focus.borrow_mut().clear();
            self.dirty.set(true);
        }
        found
    }

    /// A click while a block is focused moves the focus onto the clicked
    /// block, so the next `enter` or `y` acts on it. With no focus the
    /// click leaves the keyboard alone: the mouse never takes it from the
    /// prompt.
    fn move_focus_on_click(&mut self, id: &str) {
        if !self.focus.borrow().is_focused() {
            return;
        }
        self.focus.borrow_mut().focus(id);
        let has_file = self.saved_file_of(id).is_some();
        self.focus.borrow_mut().set_has_file(has_file);
        sync_fold_focus(self);
    }

    /// The picture or clip that the call `id` saved.
    fn saved_file_of(&self, id: &str) -> Option<String> {
        self.tool_blocks()
            .iter()
            .rev()
            .find(|block| block.borrow().tool_call_id() == id)
            .and_then(|block| block.borrow().saved_file())
    }

    /// `o` on a focused picture or clip: opens its file in the desktop's own
    /// viewer.
    fn open_focused_file(&mut self) {
        let id = self.focus.borrow().focused_call().map(str::to_string);
        let Some(path) = id.and_then(|id| self.saved_file_of(&id)) else {
            return;
        };
        if crate::login_controller::open_media_file(&path) {
            self.show_status(&format!("Opening {path}"));
        } else {
            self.show_status(&format!("{path} is not there any more."));
        }
    }

    /// A click on chat row `rel` (laid out at `width`), `context` screen
    /// rows under the transcript's first screen row. On a header row it
    /// toggles the block, on a fold line it opens it, and the header keeps
    /// its screen row. A block that cannot open says so in the status slot.
    /// Any other row does nothing.
    pub(crate) fn click_fold(&mut self, rel: usize, width: u16, context: i64) {
        let Some((found, hit)) = fold_at(&self.transcript.chat, width, rel) else {
            return;
        };
        self.move_focus_on_click(&found.fold.id);
        self.dirty.set(true);
        if !found.fold.can_open {
            self.show_status(&cannot_open_notice(&found.fold));
            return;
        }
        let expanded = match hit {
            FoldHit::Header => !found.fold.expanded,
            FoldHit::FoldLine => true,
        };
        // The header's own screen row: the clicked row, less the rows the
        // click sits under the header's first row.
        let under = found
            .header_row()
            .map_or(0, |header| rel.saturating_sub(header));
        set_fold_held(
            &mut self.tui,
            &self.transcript.chat,
            self.scroll_body.as_ref(),
            &found.host,
            &found.fold.id,
            expanded,
            Some(context - under as i64),
        );
    }

    /// `enter` on a focused block: open it in place, or fold it back to
    /// its header. A header in view keeps its screen row while the body
    /// opens under it; with the header off screen the top row stays put.
    fn toggle_focused(&mut self) {
        let Some(found) = self.focused_fold() else {
            return;
        };
        self.dirty.set(true);
        if !found.fold.can_open {
            self.show_status(&cannot_open_notice(&found.fold));
            return;
        }
        let screen = fold_buffer_row(
            &self.tui,
            &self.transcript.chat,
            self.scroll_body.as_ref(),
            &found.fold.id,
        )
        .and_then(|row| self.tui.transcript_screen_row(row));
        set_fold_held(
            &mut self.tui,
            &self.transcript.chat,
            self.scroll_body.as_ref(),
            &found.host,
            &found.fold.id,
            !found.fold.expanded,
            screen,
        );
    }

    /// `ctrl+x o`: open every block that can open, or close the open ones
    /// when any is open. A live view stays live, and a pinned one keeps its
    /// top row. Focus does not move.
    pub(crate) fn toggle_all_tool_rows(&mut self) {
        let folds = focus_folds(self);
        let states: Vec<(bool, bool)> = folds
            .iter()
            .map(|found| (found.fold.expanded, found.fold.can_open))
            .collect();
        let plan = toggle_all_plan(&states);
        if plan.changed.is_empty() {
            self.show_status("No blocks to open yet.");
            return;
        }
        let anchor = capture_top(&self.tui, &self.transcript.chat, self.scroll_body.as_ref());
        for &index in &plan.changed {
            let found = &folds[index];
            if let Some(host) = found.host.borrow_mut().fold_host_mut() {
                host.set_fold_expanded(&found.fold.id, plan.expanded);
            }
        }
        reanchor_top(
            &mut self.tui,
            &self.transcript.chat,
            self.scroll_body.as_ref(),
            anchor,
        );
        self.dirty.set(true);
    }

    /// The session's raw result text for one tool call: the last result with
    /// the id, text segments joined, images left out. Rebuilds read the same
    /// messages the live path drew.
    fn tool_result_text(&self, call_id: &str) -> Option<String> {
        let mut out = None;
        for message in self.session.messages() {
            if let AgentMessage::ToolResult(result) = message {
                if result.tool_call_id == call_id {
                    out = Some(
                        result
                            .content
                            .iter()
                            .filter_map(|content| match content {
                                Content::Text(text) => Some(text.text.as_str()),
                                _ => None,
                            })
                            .collect::<String>(),
                    );
                }
            }
        }
        out
    }

    /// `y` on a focused block: copy its raw text off the UI thread, never
    /// the rendered rows. A tool call's output comes from the session; any
    /// other block gives its own text. Names the block, so the notice says
    /// what landed.
    fn copy_focused(&mut self) {
        let Some(found) = self.focused_fold() else {
            return;
        };
        let label = found.fold.label.clone();
        let own = found
            .host
            .borrow()
            .fold_host()
            .and_then(|host| host.fold_text(&found.fold.id));
        let (raw, subject) = match own {
            Some(text) => (Some(text), label.clone()),
            None => (
                self.tool_result_text(&found.fold.id),
                format!("{label} output"),
            ),
        };
        let Some(raw) = raw.filter(|text| !text.trim().is_empty()) else {
            self.show_status(&format!("{label}: no output to copy yet."));
            return;
        };
        let tx = self.tx.clone();
        hoocode_runtime::spawn_thread("hoocode-ui-task", move || {
            let host = SystemClipboardHost {
                native: super::super::clipboard::native_clipboard_writer(),
            };
            let result = copy_to_clipboard(&host, &raw)
                .map(|()| raw.len())
                .map_err(|error| error.to_string());
            let _ = tx.send(AppEvent::CopyRawDone(subject, result));
        });
    }

    /// The end of a `y` copy: name what landed, in bytes.
    pub(crate) fn finish_raw_copy(&mut self, subject: &str, result: Result<usize, String>) {
        match result {
            Ok(bytes) => self.show_status(&format!("Copied {subject} ({bytes} bytes).")),
            Err(reason) => self.show_error(&format!("Could not copy the {subject}: {reason}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::step_target;

    #[test]
    fn stepping_past_either_end_names_it() {
        assert_eq!(step_target(0, None, true), Err("No blocks to focus yet."));
        assert_eq!(step_target(3, None, true), Ok(0));
        assert_eq!(step_target(3, None, false), Ok(2));
        assert_eq!(step_target(3, Some(0), true), Ok(1));
        assert_eq!(step_target(3, Some(1), false), Ok(0));
        assert_eq!(
            step_target(3, Some(2), true),
            Err("Already on the newest block.")
        );
        assert_eq!(
            step_target(3, Some(0), false),
            Err("Already on the oldest block.")
        );
    }
}

/// The blocks that open in place, through the paths a person uses: a click
/// on the header row, `enter` on the focus, `ctrl+x o`, and the focus walk.
/// Every kind of block of the transcript goes through the same list.
#[cfg(test)]
mod block_tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use hoocode_agent_types::{
        AgentEvent, BranchSummaryMessage, CompactionSummaryMessage, CustomMessage,
    };
    use hoocode_ai_types::{AssistantMessage, Content, ThinkingContent, UserContent};
    use hoocode_code_agent_session::JOB_WAKE_MESSAGE;
    use hoocode_code_task_store::{
        task_store, AgentStats, CreateTaskOptions, TaskAgentKind, TaskAgentPatch, TaskAgentState,
        TaskPatch, TaskSource, TaskStatus, PLAN_IDLE_MESSAGES,
    };
    use hoocode_code_tools_optin::todo::{create_todo_write_tool_definition, StoreRef};
    use hoocode_code_tui_widgets::background_notice::{
        BackgroundNotice, BackgroundNoticeComponent, NoticeVerdict,
    };
    use hoocode_code_tui_widgets::custom_message::{
        BranchSummaryMessageComponent, CompactionSummaryMessageComponent, CustomMessageComponent,
    };
    use hoocode_code_tui_widgets::injected_row::InjectedRowComponent;
    use hoocode_code_tui_widgets::tool_chain::{ChainState, ToolChainComponent};
    use hoocode_code_tui_widgets::tool_execution::{ToolExecutionComponent, ToolExecutionOptions};
    use hoocode_code_tui_widgets::tool_signal::ToolResult;
    use hoocode_code_tui_widgets::tools::builtin_tool_definition;
    use hoocode_code_tui_widgets::{AssistantMessageComponent, ThinkingDisplay};
    use hoocode_tui_render::{Component, ComponentHandle};

    use super::super::super::chrome::is_turn_row;
    use super::super::super::test_support::test_mode;
    use super::*;
    use crate::expandable_text::ExpandableText;

    fn add<C: Component + 'static>(mode: &mut Mode, component: C) {
        let handle: ComponentHandle = Rc::new(RefCell::new(component));
        mode.add_to_chat(handle);
    }

    fn thinking_message() -> AssistantMessage {
        AssistantMessage {
            content: vec![Content::Thinking(ThinkingContent {
                thinking: "Weighing the options. The first one hides a trap.".into(),
                signature: Some(String::new()),
                ..Default::default()
            })],
            ..Default::default()
        }
    }

    /// One block of every kind that opens in place besides a tool call.
    fn mode_with_every_block(display: ThinkingDisplay) -> Mode {
        let mut mode = test_mode(None);
        let markdown = mode.markdown_theme();
        add(
            &mut mode,
            AssistantMessageComponent::with_theme(
                Some(&thinking_message()),
                display,
                markdown.clone(),
                "",
            ),
        );
        add(
            &mut mode,
            SkillBlockComponent::new("write-tests", "one\ntwo\nthree"),
        );
        add(
            &mut mode,
            BackgroundNoticeComponent::with_elapsed(
                BackgroundNotice {
                    label: "explore#4".into(),
                    description: "audit the db layer".into(),
                    call_id: None,
                    verdict: NoticeVerdict::Finished,
                    partial: false,
                    summary: "Mapped the module".into(),
                    body: String::new(),
                    model: Some("haiku-5-5".into()),
                    effort: None,
                    already_read: false,
                },
                Some("1m27s".into()),
            ),
        );
        let mut bash = BashExecutionComponent::new("cargo test", false);
        bash.append_output("one\ntwo\nthree\nfour\nfive\nsix\nseven\n");
        bash.set_complete(Some(0), false, None, None);
        add(&mut mode, bash);
        add(
            &mut mode,
            CompactionSummaryMessageComponent::new(
                CompactionSummaryMessage {
                    summary: "What the turns settled.".into(),
                    tokens_before: 12_400,
                    tokens_after: Some(3_100),
                    timestamp: 0,
                    mission_range: Some((1, 3)),
                },
                markdown.clone(),
            ),
        );
        add(
            &mut mode,
            BranchSummaryMessageComponent::new(
                BranchSummaryMessage {
                    summary: "The branch tried a parser rewrite.".into(),
                    from_id: "a".into(),
                    timestamp: 0,
                },
                markdown.clone(),
            ),
        );
        add(
            &mut mode,
            CustomMessageComponent::new(
                CustomMessage {
                    custom_type: "note".into(),
                    content: UserContent::Text("A note\nwith two lines".into()),
                    display: true,
                    details: None,
                    timestamp: 0,
                },
                markdown,
            ),
        );
        add(
            &mut mode,
            ExpandableText::new(
                String::new,
                || "[Skills]\n  /skill:alpha".to_string(),
                false,
                0,
                0,
            )
            .with_header(" Resources".to_string()),
        );
        mode
    }

    /// The loop's real notice text: the glance header, the machine line, and
    /// the Agent tool's body with the answer.
    const NOTICE_TEXT: &str = "› ● explore#1  Scout perf + tab switcher · done · deepseek-v4.1-flash\n  call_01a2|fc_01a2 · resume_task_id: explore#1 · full result below\nexplore#1 (\"Scout perf + tab switcher\") finished ● — **Status: complete**.\n[model: opencode-go/deepseek-v4.1-flash, effort high]\nresume_task_id: explore#1\n\n## Summary\n- one";

    fn user_text(text: &str) -> AgentMessage {
        AgentMessage::User(hoocode_ai_types::UserMessage {
            content: vec![Content::text(text)].into(),
            timestamp: 0,
        })
    }

    #[test]
    fn a_background_notice_opens_its_turn_without_a_mission_header() {
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("run it"), true);
        mode.add_message_to_chat(&user_text(NOTICE_TEXT), true);

        let rows: Vec<String> = mode
            .transcript
            .chat
            .borrow()
            .children()
            .iter()
            .map(|child| {
                hoocode_tui_util::strip_vt_control_characters(
                    &child.borrow_mut().render(100).join("\n"),
                )
            })
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("● explore#1")),
            "{rows:?}"
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("› ●") || row.contains("full result below")),
            "{rows:?}"
        );
        // The notice still opens its own turn, as the prompt before it did.
        let missions = &mode.transcript.missions;
        assert_eq!(missions.len(), 2);
        assert_eq!(missions[1].seq, 2);
        assert!(!missions[1].landed);
        // The notice is not a prompt the user typed.
        assert_eq!(mode.editor.borrow().editor.history(), ["run it"]);
    }

    #[test]
    fn a_result_goes_into_the_row_of_its_call() {
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("run it"), true);
        let block = mode.new_tool_block(
            "Agent",
            "call_01a2|fc_01a2",
            serde_json::json!({"subagent_type": "explore", "description": "Scout perf"}),
            None,
            None,
        );
        mode.attach_tool_block(block.clone());
        block.borrow_mut().update_result(
            ToolResult {
                content: vec![Content::text("Started.")],
                details: serde_json::json!({"background": true, "status": "running"}),
                is_error: false,
            },
            false,
        );
        let answer = ALREADY_READ_TEXT.replace(
            "(Already read with AgentOutput(\"explore#1\").)",
            "The switcher is slow.",
        );
        mode.add_message_to_chat(&user_text(&answer), true);
        assert!(!block.borrow().awaits_result());
        assert_eq!(
            block
                .borrow()
                .facts(&hoocode_tui_ratatui::Palette::current())
                .len(),
            1
        );
        // No row of its own; the turn it starts still opens.
        assert!(mode.transcript.background_notices.is_empty());
        let drawn = mode.transcript.chat.borrow_mut().render(100).join("\n");
        assert!(!drawn.contains("explore#1"), "{drawn}");
        assert_eq!(drawn.matches("Scout perf").count(), 1, "{drawn}");
        assert_eq!(mode.transcript.missions.len(), 2);
        // A second message with the same id has no waiting row: it is shown.
        mode.add_message_to_chat(&user_text(&answer), true);
        assert_eq!(mode.transcript.background_notices.len(), 1);
    }

    /// The notice the loop writes when AgentOutput collected the answer first:
    /// only the bare note, the AgentOutput row above holds the answer.
    const ALREADY_READ_TEXT: &str = "› ● explore#1  Scout perf + tab switcher · done · deepseek-v4.1-flash\n  call_01a2|fc_01a2 · resume_task_id: explore#1 · full result below\nexplore#1 (\"Scout perf + tab switcher\") finished ● — **Status: complete**.\n[model: opencode-go/deepseek-v4.1-flash, effort high]\nresume_task_id: explore#1\n\n(Already read with AgentOutput(\"explore#1\").)";

    #[test]
    fn an_already_read_notice_opens_its_turn_and_draws_nothing() {
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("run it"), true);
        let before = mode.transcript.chat.borrow().children().len();
        mode.add_message_to_chat(&user_text(ALREADY_READ_TEXT), true);
        // No row and no spacer: the chat is as it was.
        assert_eq!(mode.transcript.chat.borrow().children().len(), before);
        assert!(mode.transcript.background_notices.is_empty());
        // The turn still opens, so landing and the outline keep working.
        let missions = &mode.transcript.missions;
        assert_eq!(missions.len(), 2);
        assert_eq!(missions[1].seq, 2);
        assert!(!missions[1].landed);
        assert_eq!(mode.editor.borrow().editor.history(), ["run it"]);
    }

    #[test]
    fn a_notice_with_an_answer_still_adds_its_row() {
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("run it"), true);
        let before = mode.transcript.chat.borrow().children().len();
        mode.add_message_to_chat(&user_text(NOTICE_TEXT), true);
        // The turn's spacer, then the row.
        assert_eq!(mode.transcript.chat.borrow().children().len(), before + 2);
        assert_eq!(mode.transcript.background_notices.len(), 1);
    }

    /// The chat's children, each rendered and stripped of its control codes.
    fn chat_rows(mode: &mut Mode) -> Vec<String> {
        mode.transcript
            .chat
            .borrow()
            .children()
            .iter()
            .flat_map(|child| child.borrow_mut().render(100))
            .map(|row| hoocode_tui_util::strip_vt_control_characters(&row))
            .collect()
    }

    /// A tool call in the transcript: it opens a chain in the current turn.
    fn attach_read(mode: &mut Mode, id: &str) {
        let block = mode.new_tool_block(
            "Read",
            id,
            serde_json::json!({"file_path": "/work/a.rs"}),
            None,
            None,
        );
        mode.attach_tool_block(block);
    }

    /// A mode with one turn running: its mission is open and a tool call has
    /// opened a chain. `prompt_pending` is the running state the mode reads
    /// (`turn_running`), set here instead of driving a faux model.
    fn mode_with_running_turn() -> Mode {
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("run it"), true);
        attach_read(&mut mode, "call_1");
        mode.prompt_pending = true;
        mode
    }

    #[test]
    fn a_notice_mid_run_folds_into_the_running_turn() {
        let mut mode = mode_with_running_turn();
        assert_eq!(mode.transcript.missions.len(), 1);
        assert_eq!(mode.transcript.unlanded_current(), Some(1));
        mode.add_message_to_chat(&user_text(NOTICE_TEXT), true);
        assert_eq!(mode.transcript.missions.len(), 1, "no new mission");
        assert!(
            !mode.transcript.missions[0].landed,
            "the running turn is not landed"
        );
        assert_eq!(mode.transcript.background_notices.len(), 1);
        assert!(
            chat_rows(&mut mode)
                .iter()
                .any(|row| row.contains("● explore#1")),
            "the notice row is in the chat"
        );
        // A following tool block lands in the same mission, in a new chain.
        attach_read(&mut mode, "call_2");
        assert_eq!(mode.transcript.current_mission(), Some(1));
        assert_eq!(mode.transcript.missions.len(), 1);
        assert_eq!(mode.transcript.chains.len(), 2);
    }

    #[test]
    fn an_already_read_notice_mid_run_changes_nothing() {
        let mut mode = mode_with_running_turn();
        let children = mode.transcript.chat.borrow().children().len();
        mode.add_message_to_chat(&user_text(ALREADY_READ_TEXT), true);
        assert_eq!(mode.transcript.chat.borrow().children().len(), children);
        assert_eq!(mode.transcript.missions.len(), 1);
        assert!(mode.transcript.background_notices.is_empty());
        assert!(!mode.transcript.missions[0].landed);
    }

    #[test]
    fn an_idle_notice_opens_a_new_turn() {
        // The same rows, with no turn running: the notice opens its own turn,
        // as the loop's new run does.
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("run it"), true);
        attach_read(&mut mode, "call_1");
        mode.add_message_to_chat(&user_text(NOTICE_TEXT), true);
        assert_eq!(mode.transcript.missions.len(), 2);
        assert!(mode.transcript.missions[0].landed, "the last turn ended");
    }

    #[test]
    fn two_notices_back_to_back_mid_run_both_fold_in() {
        let mut mode = mode_with_running_turn();
        mode.add_message_to_chat(&user_text(NOTICE_TEXT), true);
        mode.add_message_to_chat(&user_text(NOTICE_TEXT), true);
        assert_eq!(mode.transcript.missions.len(), 1);
        assert_eq!(mode.transcript.background_notices.len(), 2);
    }

    /// A saved notice is replayed, never live: rebuilt while a turn runs (a
    /// thinking toggle, a compaction end), it opens its own turn as it does
    /// idle, and an already-read one a silent turn. The same missions as idle.
    #[test]
    fn a_saved_notice_replays_as_it_does_idle_even_mid_run() {
        let saved = [
            user_text("run it"),
            user_text(NOTICE_TEXT),
            user_text(ALREADY_READ_TEXT),
        ];
        let mut idle = test_mode(None);
        idle.render_session_context(&saved, false);
        let mut running = test_mode(None);
        running.prompt_pending = true;
        running.render_session_context(&saved, false);

        assert_eq!(idle.transcript.missions.len(), 3);
        assert_eq!(running.transcript.missions.len(), 3);
        assert_eq!(running.transcript.missions[1].seq, 2);
        assert_eq!(
            running.transcript.background_notices.len(),
            idle.transcript.background_notices.len()
        );
        assert_eq!(running.transcript.background_notices.len(), 1);
        assert!(!running.replaying, "the replay ends with the flag reset");
        let rows = chat_rows(&mut running);
        assert!(rows.iter().any(|row| row.contains("● explore#1")));
        assert!(!rows.iter().any(|row| row.contains("› ●")));
    }

    /// An assistant message that calls `call_1`, as the model sends it.
    fn assistant_calls_a_tool() -> AgentMessage {
        AgentMessage::Assistant(hoocode_ai_types::AssistantMessage {
            content: vec![Content::ToolCall(hoocode_ai_types::ToolCallContent {
                id: "call_1".into(),
                name: "Read".into(),
                arguments: serde_json::json!({"file_path": "/work/a.rs"}),
                thought_signature: None,
            })],
            stop_reason: StopReason::ToolUse,
            ..Default::default()
        })
    }

    /// The loop's notice as the agent loop sends it: two text blocks, the
    /// glance row and the body (the real shape of a background notice).
    fn notice_message() -> AgentMessage {
        AgentMessage::User(hoocode_ai_types::UserMessage {
            content: vec![
                Content::text(
                    "› ● explore#1  scan · done · haiku-5-5\n  call_1 · resume_task_id: explore#1 · full result below\n",
                ),
                Content::text(
                    "explore#1 (\"scan\") finished ● — Mapped it.\n[model: anthropic/claude-haiku-5-5, effort high]\nresume_task_id: explore#1\n\n## Summary\n- one",
                ),
            ]
            .into(),
            timestamp: 0,
        })
    }

    /// One agent event as the UI loop hands it on: the session's `AgentStart`
    /// sets the turn's cost anchor (`mode/mod.rs`), then the event is handled.
    fn live_event(mode: &mut Mode, event: AgentEvent) {
        if matches!(event, AgentEvent::AgentStart) && mode.turn_cost_anchor.is_none() {
            let totals = hoocode_code_agent_session::stats::sum_assistant_usage(
                mode.session.session_manager().entries(),
            );
            mode.turn_cost_anchor = Some((totals, Instant::now()));
        }
        mode.handle_session_event(AgentSessionEvent::Agent(event));
    }

    /// The live path end to end: the prompt starts, the run calls a tool, a
    /// notice arrives between two model calls, the run answers and ends. The
    /// notice folds into the one turn, which lands once, at the end.
    #[test]
    fn a_notice_between_model_calls_of_a_real_run_folds_into_its_turn() {
        // MessageStart resets the process task store, which the detached tests read.
        let _guard = crate::mode::detached_tests::lock();
        let mut mode = test_mode(None);
        mode.start_prompt("run it".into(), Vec::new(), true);
        assert!(mode.prompt_pending);

        let prompt = user_text("run it");
        let call = assistant_calls_a_tool();
        let answer = AgentMessage::Assistant(hoocode_ai_types::AssistantMessage {
            content: vec![Content::text("Done.")],
            stop_reason: StopReason::Stop,
            ..Default::default()
        });
        live_event(&mut mode, AgentEvent::AgentStart);
        live_event(
            &mut mode,
            AgentEvent::MessageStart {
                message: prompt.clone(),
            },
        );
        live_event(&mut mode, AgentEvent::MessageEnd { message: prompt });
        live_event(
            &mut mode,
            AgentEvent::MessageStart {
                message: call.clone(),
            },
        );
        live_event(&mut mode, AgentEvent::MessageEnd { message: call });
        live_event(
            &mut mode,
            AgentEvent::ToolExecutionStart {
                tool_call_id: "call_1".into(),
                tool_name: "Read".into(),
                args: serde_json::json!({"file_path": "/work/a.rs"}),
                origin: None,
                render: None,
            },
        );
        live_event(
            &mut mode,
            AgentEvent::ToolExecutionEnd {
                tool_call_id: "call_1".into(),
                tool_name: "Read".into(),
                result: hoocode_agent_types::AgentToolResult {
                    content: vec![Content::text("fn main() {}")],
                    details: serde_json::Value::Null,
                    terminate: false,
                },
                is_error: false,
            },
        );
        live_event(
            &mut mode,
            AgentEvent::MessageStart {
                message: notice_message(),
            },
        );
        live_event(
            &mut mode,
            AgentEvent::MessageEnd {
                message: notice_message(),
            },
        );
        assert_eq!(
            mode.transcript.missions.len(),
            1,
            "no new turn for the notice"
        );
        assert!(
            !mode.transcript.missions[0].landed,
            "the turn is still running"
        );
        assert_eq!(mode.transcript.background_notices.len(), 1);

        live_event(
            &mut mode,
            AgentEvent::MessageStart {
                message: answer.clone(),
            },
        );
        live_event(&mut mode, AgentEvent::MessageEnd { message: answer });
        live_event(&mut mode, AgentEvent::AgentEnd { messages: vec![] });
        // The test agent has no model, so the spawned prompt reports its own
        // failure at once. The run's outcome is the messages above, so the
        // turn ends here with the clean stop they reached.
        let prompt_done = std::iter::from_fn(|| mode.rx.recv_timeout(Duration::from_secs(10)).ok())
            .find(|event| matches!(event, AppEvent::PromptDone(_)));
        assert!(
            prompt_done.is_some(),
            "the spawned prompt reports PromptDone"
        );
        mode.on_prompt_done(Ok(()), &mut Vec::new());

        assert_eq!(mode.transcript.missions.len(), 1);
        assert!(mode.transcript.missions[0].landed, "landed at the end");
        assert_eq!(mode.transcript.missions[0].start, 0);
        let rows = chat_rows(&mut mode);
        let header = rows.iter().position(|row| row.contains("› run it"));
        let notice = rows.iter().position(|row| row.contains("● explore#1"));
        assert!(header.is_some() && notice.is_some(), "{rows:?}");
        assert!(header < notice, "the notice sits below the turn's header");
        assert_eq!(
            rows.iter().filter(|row| row.contains("› run it")).count(),
            1,
            "{rows:?}"
        );
    }

    /// The task store is process-wide: each plan test starts from an empty one
    /// and holds the lock the other store-reading tests take.
    fn fresh_store() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::mode::detached_tests::lock();
        task_store().clear();
        guard
    }

    /// TodoWrite publishes the plan to the process store, as the tool does.
    fn write_plan(items: &[(&str, &str)]) {
        let tool = create_todo_write_tool_definition(StoreRef::Global);
        let todos: Vec<serde_json::Value> = items
            .iter()
            .map(|(content, status)| serde_json::json!({ "content": content, "status": status }))
            .collect();
        (tool.execute)(
            "plan".into(),
            serde_json::json!({ "todos": todos }),
            None,
            None,
            None,
        )
        .expect("TodoWrite succeeds");
    }

    fn plan_titles() -> Vec<String> {
        task_store()
            .list()
            .into_iter()
            .filter(|t| t.is_plan_item())
            .map(|t| t.title)
            .collect()
    }

    const OPEN_PLAN: [(&str, &str); 3] = [
        ("Read the spec", "completed"),
        ("Write the parser", "in_progress"),
        ("Ship it", "pending"),
    ];
    const OPEN_TITLES: [&str; 3] = ["Read the spec", "Write the parser", "Ship it"];

    /// A message as the loop delivers it: it begins and ends like any user message.
    fn deliver(mode: &mut Mode, message: AgentMessage) {
        live_event(
            mode,
            AgentEvent::MessageStart {
                message: message.clone(),
            },
        );
        live_event(mode, AgentEvent::MessageEnd { message });
    }

    /// Three subagent notices with no TodoWrite between them: the open plan is
    /// still whole. The notices are not new turns the person started.
    #[test]
    fn notices_between_plan_writes_keep_an_open_plan() {
        let _guard = fresh_store();
        let mut mode = test_mode(None);
        write_plan(&OPEN_PLAN);
        for _ in 0..PLAN_IDLE_MESSAGES {
            deliver(&mut mode, notice_message());
        }
        assert_eq!(plan_titles(), OPEN_TITLES);
    }

    /// A finished plan goes at the next typed prompt; a notice before it keeps it.
    #[test]
    fn a_notice_after_a_finished_plan_keeps_it_until_a_typed_prompt() {
        let _guard = fresh_store();
        let mut mode = test_mode(None);
        write_plan(&[("Read the spec", "completed"), ("Ship it", "completed")]);
        deliver(&mut mode, notice_message());
        assert_eq!(plan_titles(), ["Read the spec", "Ship it"]);
        deliver(&mut mode, user_text("thanks, what next?"));
        assert!(plan_titles().is_empty());
    }

    /// The shell wake, a fallback result and an unexpected failure are injected
    /// too: none of them resets the open plan.
    #[test]
    fn the_shell_wake_and_other_injected_results_keep_the_plan() {
        let _guard = fresh_store();
        let mut mode = test_mode(None);
        write_plan(&OPEN_PLAN);
        deliver(&mut mode, user_text(JOB_WAKE_MESSAGE));
        deliver(
            &mut mode,
            user_text("Background tool \"Agent\" (id x) finished:bg-result: done"),
        );
        deliver(
            &mut mode,
            user_text("A background tool failed unexpectedly: task panicked"),
        );
        assert_eq!(plan_titles(), OPEN_TITLES);
    }

    /// Typed prompts still reset and count toward `PLAN_IDLE_MESSAGES`; the
    /// notices between them do not.
    #[test]
    fn typed_prompts_still_reset_and_count_toward_the_idle_limit() {
        let _guard = fresh_store();
        let mut mode = test_mode(None);
        write_plan(&OPEN_PLAN);
        deliver(&mut mode, user_text("first question"));
        deliver(&mut mode, user_text("second question"));
        for _ in 0..4 {
            deliver(&mut mode, notice_message());
        }
        assert_eq!(plan_titles(), OPEN_TITLES);
        deliver(&mut mode, user_text("third question"));
        assert!(plan_titles().is_empty());
    }

    /// A finished subagent's Agents row and its run survive a notice.
    #[test]
    fn a_finished_subagent_row_survives_a_notice() {
        let _guard = fresh_store();
        let mut mode = test_mode(None);
        write_plan(&[("Audit the db layer", "in_progress")]);
        let stats = AgentStats {
            input: 1200.0,
            output: 300.0,
            cost: 0.01,
        };
        task_store().upsert_agent(
            "explore#1",
            "explore",
            TaskAgentKind::Subagent,
            TaskAgentPatch {
                state: Some(TaskAgentState::Done),
                stats: Some(stats),
                ..Default::default()
            },
        );
        let run = task_store().create(
            "Scout perf",
            CreateTaskOptions {
                source: Some(TaskSource::Subagent),
                agent: Some("explore#1".into()),
                ..Default::default()
            },
        );
        task_store().update(
            run.id,
            TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        );
        deliver(&mut mode, notice_message());
        let agents = task_store().agents();
        assert!(
            agents
                .iter()
                .any(|a| a.id == "explore#1" && a.stats == Some(stats)),
            "{agents:?}"
        );
        assert!(task_store().list().iter().any(|t| t.id == run.id));
    }

    /// The wake prompt is not the user's: one dim row, no `›` header, and a
    /// turn opens for the run it starts.
    #[test]
    fn the_job_wake_draws_one_row_and_opens_a_turn() {
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("run it"), true);
        mode.add_message_to_chat(&user_text(JOB_WAKE_MESSAGE), true);
        let rows = chat_rows(&mut mode);
        let wake: Vec<&String> = rows
            .iter()
            .filter(|row| row.contains("shell jobs finished"))
            .collect();
        assert_eq!(wake, [" ● shell jobs finished"]);
        assert!(!rows.iter().any(|row| row.contains("[Notice from hoocode")));
        assert_eq!(mode.transcript.missions.len(), 2);
        assert_eq!(mode.editor.borrow().editor.history(), ["run it"]);
        let wake_component = mode
            .transcript
            .chat
            .borrow()
            .children()
            .iter()
            .find(|child| {
                child
                    .borrow()
                    .as_any()
                    .is_some_and(|any| any.is::<InjectedRowComponent>())
            })
            .cloned()
            .expect("the wake row");
        assert!(is_turn_row(&wake_component));
    }

    #[test]
    fn any_other_user_text_still_draws_its_header() {
        let mut mode = test_mode(None);
        mode.add_message_to_chat(&user_text("hello there"), true);
        let rows = chat_rows(&mut mode);
        assert!(
            rows.iter().any(|row| row.contains("› hello there")),
            "{rows:?}"
        );
    }

    /// The injected messages that draw one row, each with the row it draws:
    /// the shell wake, a background tool's result whose body does not parse
    /// (finished and failed), and an unexpected failure.
    fn injected_messages() -> [(String, &'static str); 4] {
        [
            (JOB_WAKE_MESSAGE.to_string(), " ● shell jobs finished"),
            (
                "Background tool \"Agent\" (id x) finished:bg-result: done".to_string(),
                " ● Agent finished",
            ),
            (
                "Background tool \"Agent\" (id x|fc_1) failed:boom".to_string(),
                " ⊗ Agent failed",
            ),
            (
                "A background tool failed unexpectedly: task panicked\nat frame 2".to_string(),
                " ⊗ background tool failed: task panicked",
            ),
        ]
    }

    /// Each injected message draws one dim row: no `›` prompt, no raw header,
    /// not in the prompt history. Idle, it opens a headerless turn.
    #[test]
    fn an_injected_message_draws_one_row_and_no_prompt() {
        for (text, row) in injected_messages() {
            let mut mode = test_mode(None);
            mode.add_message_to_chat(&user_text(&text), true);
            let rows = chat_rows(&mut mode);
            let body: Vec<String> = rows
                .iter()
                .filter(|r| !r.trim().is_empty())
                .cloned()
                .collect();
            assert_eq!(body, [row.to_string()], "{text}");
            assert!(!rows.iter().any(|r| r.contains('›')), "{rows:?}");
            assert!(
                !rows.iter().any(|r| r.contains("(id ")
                    || r.contains("unexpectedly")
                    || r.contains("frame 2")),
                "{rows:?}"
            );
            assert!(mode.editor.borrow().editor.history().is_empty());
            assert_eq!(mode.transcript.missions.len(), 1);
        }
    }

    /// Mid-run, the row folds into the running turn: no mission begins, the
    /// prompts above are unchanged, and the prompt history keeps only what the
    /// person typed.
    #[test]
    fn an_injected_message_folds_into_a_running_turn() {
        for (text, row) in injected_messages() {
            let mut mode = mode_with_running_turn();
            let prompts_before: Vec<String> = chat_rows(&mut mode)
                .into_iter()
                .filter(|r| r.contains('›'))
                .collect();
            mode.add_message_to_chat(&user_text(&text), true);
            assert_eq!(mode.transcript.missions.len(), 1, "no new mission");
            assert!(!mode.transcript.missions[0].landed, "{text}");
            let rows = chat_rows(&mut mode);
            let prompts: Vec<String> = rows.iter().filter(|r| r.contains('›')).cloned().collect();
            assert_eq!(prompts, prompts_before, "{text}");
            assert_eq!(
                rows.iter().filter(|r| r.contains(row)).count(),
                1,
                "{rows:?}"
            );
            assert_eq!(mode.editor.borrow().editor.history(), ["run it"]);
        }
    }

    /// The blocks of the last layout, in order.
    fn folds(mode: &mut Mode) -> Vec<FoldRef> {
        let width = mode.tui.transcript_width();
        mode.transcript.chat.borrow_mut().render(width);
        chat_folds(&mode.transcript.chat, width)
    }

    fn fold_labelled(mode: &mut Mode, label: &str) -> FoldRef {
        folds(mode)
            .into_iter()
            .find(|found| found.fold.label == label)
            .unwrap_or_else(|| panic!("no {label} block"))
    }

    fn open_state(mode: &mut Mode, id: &str) -> bool {
        folds(mode)
            .into_iter()
            .find(|found| found.fold.id == id)
            .expect("the block")
            .fold
            .expanded
    }

    const KINDS: [&str; 8] = [
        "thinking",
        "Skill",
        "Background run",
        "Shell",
        "Compaction",
        "Branch summary",
        "Message",
        "Resources",
    ];

    #[test]
    fn the_transcript_lists_every_kind_of_block_in_order() {
        let mut mode = mode_with_every_block(ThinkingDisplay::Full);
        let labels: Vec<String> = folds(&mut mode)
            .into_iter()
            .map(|found| found.fold.label)
            .collect();
        assert_eq!(labels, KINDS);
        assert!(folds(&mut mode).iter().all(|found| found.fold.can_open));
    }

    #[test]
    fn a_click_on_a_header_row_toggles_every_kind_of_block() {
        let mut mode = mode_with_every_block(ThinkingDisplay::Full);
        let width = mode.tui.transcript_width();
        for label in KINDS {
            let found = fold_labelled(&mut mode, label);
            let id = found.fold.id.clone();
            let before = found.fold.expanded;
            let row = found.header_row().expect("a header row");
            mode.click_fold(row, width, 0);
            assert_eq!(open_state(&mut mode, &id), !before, "{label}: first click");
            let found = fold_labelled(&mut mode, label);
            mode.click_fold(found.header_row().expect("a header row"), width, 0);
            assert_eq!(open_state(&mut mode, &id), before, "{label}: second click");
        }
    }

    #[test]
    fn a_click_on_a_body_row_does_nothing() {
        let mut mode = mode_with_every_block(ThinkingDisplay::Full);
        let width = mode.tui.transcript_width();
        let shell = fold_labelled(&mut mode, "Shell");
        // Open it, so it has body rows under its header.
        mode.click_fold(shell.header_row().expect("header"), width, 0);
        let shell = fold_labelled(&mut mode, "Shell");
        assert!(shell.fold.expanded);
        let header = shell.header_row().expect("header");
        for below in 1..=3 {
            mode.click_fold(header + below, width, 0);
            assert!(
                open_state(&mut mode, &shell.fold.id),
                "row {below} under the header"
            );
        }
        // Nor does a click past the last block.
        let rows = mode.transcript.chat.borrow_mut().render(width).len();
        mode.click_fold(rows + 5, width, 0);
        assert!(open_state(&mut mode, &shell.fold.id));
    }

    #[test]
    fn enter_on_the_focus_toggles_every_kind_of_block() {
        let mut mode = mode_with_every_block(ThinkingDisplay::Full);
        for label in KINDS {
            let found = fold_labelled(&mut mode, label);
            let id = found.fold.id.clone();
            let before = found.fold.expanded;
            set_focus(&mut mode, &id);
            mode.toggle_focused();
            assert_eq!(open_state(&mut mode, &id), !before, "{label}");
        }
    }

    #[test]
    fn ctrl_x_o_closes_what_is_open_then_opens_every_block() {
        let mut mode = mode_with_every_block(ThinkingDisplay::Full);
        // The skill block, the notice and the message start open, so the
        // first press closes the open ones, and the second opens all.
        mode.toggle_all_tool_rows();
        assert!(folds(&mut mode).iter().all(|found| !found.fold.expanded));
        mode.toggle_all_tool_rows();
        let all = folds(&mut mode);
        assert_eq!(all.len(), KINDS.len());
        assert!(all.iter().all(|found| found.fold.expanded));
    }

    #[test]
    fn the_focus_walk_reaches_every_block_and_hidden_thinking_is_skipped() {
        let mut mode = mode_with_every_block(ThinkingDisplay::Full);
        mode.focus_newest_and_pin();
        let mut seen = vec![mode.focus.borrow().focused_call().map(str::to_string)];
        for _ in 1..KINDS.len() {
            mode.focus_step(false);
            seen.push(mode.focus.borrow().focused_call().map(str::to_string));
        }
        let mut expected: Vec<Option<String>> = folds(&mut mode)
            .into_iter()
            .map(|found| Some(found.fold.id))
            .collect();
        expected.reverse();
        assert_eq!(seen, expected);

        // `ctrl+x b` hides the trace: it is no block to walk or open.
        let mut hidden = mode_with_every_block(ThinkingDisplay::Label);
        let labels: Vec<String> = folds(&mut hidden)
            .into_iter()
            .map(|found| found.fold.label)
            .collect();
        assert_eq!(labels, &KINDS[1..]);
        let mut omitted = mode_with_every_block(ThinkingDisplay::Omit);
        assert!(!folds(&mut omitted)
            .iter()
            .any(|found| found.fold.label == "thinking"));
    }

    #[test]
    fn the_focused_header_takes_the_gutter_and_the_marker_shows_the_state() {
        let mut mode = mode_with_every_block(ThinkingDisplay::Full);
        let width = mode.tui.transcript_width();
        let found = fold_labelled(&mut mode, "Compaction");
        set_focus(&mut mode, &found.fold.id.clone());
        let rows = mode.transcript.chat.borrow_mut().render(width);
        let header = fold_labelled(&mut mode, "Compaction")
            .header_row()
            .expect("header");
        let plain = hoocode_tui_util::strip_vt_control_characters(&rows[header]);
        assert!(plain.starts_with('›'), "{plain:?}");
        assert!(plain.trim_end().ends_with('▸'), "{plain:?}");
        mode.toggle_focused();
        let rows = mode.transcript.chat.borrow_mut().render(width);
        let header = fold_labelled(&mut mode, "Compaction")
            .header_row()
            .expect("header");
        let plain = hoocode_tui_util::strip_vt_control_characters(&rows[header]);
        assert!(plain.trim_end().ends_with('▾'), "{plain:?}");
    }

    /// A settled Shell call whose output is empty, frozen: nothing to open.
    fn frozen_empty_chain() -> ToolChainComponent {
        let definition = builtin_tool_definition("Shell").expect("the Shell tool");
        let mut block = ToolExecutionComponent::new(
            "Shell",
            "call-1",
            serde_json::json!({"command": "true"}),
            ToolExecutionOptions::default(),
            Some(definition),
            "/work",
        );
        block.update_result(
            ToolResult {
                content: vec![Content::text("")],
                details: serde_json::Value::Null,
                is_error: false,
            },
            false,
        );
        block.freeze();
        let mut chain = ToolChainComponent::new();
        chain.add(Rc::new(RefCell::new(block)));
        chain.close(ChainState::Done);
        chain
    }

    fn notice_titles(mode: &Mode) -> Vec<String> {
        let panel = mode.notifications.borrow();
        panel
            .showing()
            .into_iter()
            .chain(panel.pending())
            .map(|n| n.title.clone())
            .collect()
    }

    #[test]
    fn a_click_on_a_frozen_row_with_no_output_says_so_and_changes_nothing() {
        let mut mode = test_mode(None);
        add(&mut mode, frozen_empty_chain());
        let width = mode.tui.transcript_width();
        let found = fold_labelled(&mut mode, "Shell");
        assert!(!found.fold.can_open, "nothing to open");
        assert!(notice_titles(&mode).is_empty());
        mode.click_fold(found.header_row().expect("header"), width, 0);
        assert_eq!(notice_titles(&mode), ["Shell: no output to show."]);
        assert!(!fold_labelled(&mut mode, "Shell").fold.expanded);
    }
}
