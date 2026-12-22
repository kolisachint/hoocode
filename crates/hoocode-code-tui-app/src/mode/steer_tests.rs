//! The keys while a turn runs: Enter steers it, leader `f` (Ctrl+X f) queues a
//! follow-up for after it, and Up on an empty prompt or leader `d` takes the last
//! queued message back, whichever kind it was.
//!
//! The turn is a faux model that answers only when the test opens its gate, so
//! the session stays streaming while the keys are pressed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hoocode_code_agent_session::PromptOptions;
use hoocode_code_tui_keybindings::AppKeybindingsManager;
use hoocode_tui_render::Component;

use super::input::Action;
use super::leader::LeaderState;
use super::test_support::{streaming_mode, test_mode};
use super::*;

const CTRL_X: &str = "\x18";
const ENTER: &str = "\r";
const UP: &str = "\x1b[A";

/// A mode with one turn running and the default keymap.
fn running() -> Mode {
    AppKeybindingsManager::default().install();
    let mut mode = streaming_mode(Arc::new(tokio::sync::Notify::new()));
    mode.leader = LeaderState::new(&AppKeybindingsManager::default());
    let session = mode.session.clone();
    mode.runtime.spawn(async move {
        let _ = session.prompt("start", PromptOptions::default()).await;
    });
    wait_for(|| mode.session.is_streaming());
    mode
}

/// Polls until `ready` holds. The turn and the queue fill on the runtime, so a
/// test waits for them rather than assuming an order.
fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "the run or the queue never filled"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Sends one key the way the screen does: the leader first, then the prompt
/// editor, then the actions the editor queued, each handled in order.
fn press(mode: &mut Mode, data: &str) {
    if !mode.leader_takes_key_at(data, Instant::now()) {
        mode.editor.borrow_mut().render(80);
        mode.editor.borrow_mut().handle_input(data);
    }
    let actions: Vec<Action> = mode.actions.borrow_mut().drain(..).collect();
    for action in actions {
        mode.handle_action(action);
    }
}

fn type_text(mode: &mut Mode, text: &str) {
    for c in text.chars() {
        press(mode, &c.to_string());
    }
}

fn prompt_text(mode: &Mode) -> String {
    mode.editor.borrow().editor.get_text()
}

/// The queued `(steering, follow-up)` messages.
fn queues(mode: &Mode) -> (Vec<String>, Vec<String>) {
    (
        mode.session.get_steering_messages(),
        mode.session.get_follow_up_messages(),
    )
}

/// Waits until the agent holds a queued message too, which is when a take-back
/// can find it. Then refreshes the queue display, as the screen does on the
/// session's `QueueUpdate` (no event loop runs here), and reads the queues.
fn queued(mode: &mut Mode) -> (Vec<String>, Vec<String>) {
    wait_for(|| mode.session.agent().has_queued_messages());
    mode.update_pending_messages_display();
    queues(mode)
}

#[test]
fn enter_while_a_turn_runs_steers_it() {
    let mut mode = running();
    type_text(&mut mode, "change course");
    press(&mut mode, ENTER);
    assert_eq!(
        queued(&mut mode),
        (vec!["change course".to_string()], vec![])
    );
    assert_eq!(prompt_text(&mode), "");
}

#[test]
fn leader_f_while_a_turn_runs_queues_a_follow_up() {
    let mut mode = running();
    type_text(&mut mode, "after this");
    press(&mut mode, CTRL_X);
    press(&mut mode, "f");
    assert_eq!(queued(&mut mode), (vec![], vec!["after this".to_string()]));
    assert_eq!(prompt_text(&mode), "");
}

#[test]
fn up_on_an_empty_prompt_takes_back_a_steer() {
    let mut mode = running();
    type_text(&mut mode, "steer");
    press(&mut mode, ENTER);
    queued(&mut mode);
    press(&mut mode, UP);
    assert_eq!(prompt_text(&mode), "steer");
    assert_eq!(queues(&mode), (vec![], vec![]));
}

#[test]
fn up_on_an_empty_prompt_takes_back_a_follow_up() {
    let mut mode = running();
    type_text(&mut mode, "later");
    press(&mut mode, CTRL_X);
    press(&mut mode, "f");
    queued(&mut mode);
    press(&mut mode, UP);
    assert_eq!(prompt_text(&mode), "later");
    assert_eq!(queues(&mode), (vec![], vec![]));
}

#[test]
fn leader_d_takes_back_a_steer() {
    let mut mode = running();
    type_text(&mut mode, "steer");
    press(&mut mode, ENTER);
    queued(&mut mode);
    press(&mut mode, CTRL_X);
    press(&mut mode, "d");
    assert_eq!(prompt_text(&mode), "steer");
    assert_eq!(queues(&mode), (vec![], vec![]));
}

#[test]
fn leader_f_with_an_image_marker_sends_its_path_not_the_marker() {
    let mut mode = running();
    let path = "/tmp/hoocode-clipboard-test.png";
    mode.editor
        .borrow_mut()
        .editor
        .insert_image_at_cursor(path, "clipboard.png");
    assert!(
        mode.editor.borrow().editor.get_text().contains("[image #"),
        "the marker is what the prompt shows"
    );
    mode.handle_follow_up();
    let (_, follow_up) = queued(&mut mode);
    assert_eq!(follow_up, vec![path.to_string()]);
}

#[test]
fn leader_f_with_a_collapsed_paste_sends_its_content_not_the_marker() {
    let mut mode = running();
    let pasted = (1..=11)
        .map(|n| format!("pasted line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    mode.editor
        .borrow_mut()
        .editor
        .handle_input(&format!("\u{1b}[200~{pasted}\u{1b}[201~"));
    assert!(
        mode.editor.borrow().editor.get_text().contains("[paste #"),
        "the prompt shows the collapsed marker"
    );
    mode.handle_follow_up();
    let (_, follow_up) = queued(&mut mode);
    assert_eq!(follow_up, vec![pasted]);
}

#[test]
fn leader_f_while_idle_sends_the_expanded_text() {
    // No model: submit puts the text back in the prompt, which is
    // where the expanded path must appear — not the marker.
    let mut mode = test_mode(None);
    mode.editor
        .borrow_mut()
        .editor
        .insert_image_at_cursor("/tmp/hoocode-clipboard-idle.png", "clipboard.png");
    mode.handle_follow_up();
    assert_eq!(
        mode.editor.borrow().editor.get_text(),
        "/tmp/hoocode-clipboard-idle.png"
    );
}

#[test]
fn leader_f_while_compacting_queues_the_expanded_text() {
    // A gated faux model: compaction reaches its call and stays there
    // until the gate opens, so the compacting window is held open.
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut mode = streaming_mode(gate.clone());
    let big = "x".repeat(200_000);
    {
        let mut manager = mode.session.session_manager();
        for _ in 0..3 {
            manager.append_message(hoocode_agent_types::AgentMessage::User(
                hoocode_ai_types::UserMessage {
                    content: hoocode_ai_types::UserContent::Text(big.clone()),
                    timestamp: 0,
                },
            ));
            manager.append_message(hoocode_agent_types::AgentMessage::Assistant(
                hoocode_ai_types::AssistantMessage {
                    content: vec![hoocode_ai_types::Content::text(big.clone())],
                    ..Default::default()
                },
            ));
        }
    }
    let session = mode.session.clone();
    mode.runtime.spawn(async move {
        let _ = session.compact(None, None).await;
    });
    // Spin-poll: compaction here fails fast at provider resolution, so
    // the compacting window is only as long as its preparation.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !mode.session.is_compacting() {
        assert!(Instant::now() < deadline, "compaction never started");
        std::thread::yield_now();
    }
    mode.editor
        .borrow_mut()
        .editor
        .insert_image_at_cursor("/tmp/hoocode-clipboard-compacting.png", "clipboard.png");
    mode.handle_follow_up();
    assert_eq!(
        mode.compaction_queue,
        vec![(
            "/tmp/hoocode-clipboard-compacting.png".to_string(),
            StreamingBehavior::FollowUp
        )]
    );
    mode.session.abort_compaction();
    gate.notify_one();
}

#[test]
fn leader_d_takes_back_a_follow_up() {
    let mut mode = running();
    type_text(&mut mode, "later");
    press(&mut mode, CTRL_X);
    press(&mut mode, "f");
    queued(&mut mode);
    press(&mut mode, CTRL_X);
    press(&mut mode, "d");
    assert_eq!(prompt_text(&mode), "later");
    assert_eq!(queues(&mode), (vec![], vec![]));
}
