//! The clearance card (M6, spec §4 c1, r5): the warn frame over a gated
//! call, the REACH line from the call's real data, and each key's answer.
//! The theme lock pins the palette so the goldens hold.

use std::cell::RefCell;
use std::rc::Rc;

use hoocode_code_permissions::{describe_tool, reach_for, ClearanceChoice, ClearanceInfo};
use hoocode_code_tui_app::clearance_card::ClearanceCard;
use hoocode_tui_render::assert_golden;
use hoocode_tui_render::golden::render_golden;
use hoocode_tui_render::Component;
use hoocode_tui_util::visible_width;
use serde_json::json;

use crate::support::{lock, look, plain, Look};

type Answered = Rc<RefCell<Option<ClearanceChoice>>>;

fn shell_info(detail: &str) -> ClearanceInfo {
    let input = json!({"command": detail.trim_start_matches("$ ").trim_start()});
    ClearanceInfo {
        tool: "Shell".to_string(),
        detail: detail.to_string(),
        mode: "build".to_string(),
        step: None,
        reach: reach_for("Shell", &input),
        from: None,
        run: None,
    }
}

fn card(info: ClearanceInfo) -> (ClearanceCard, Answered) {
    let answered: Answered = Rc::default();
    let sink = answered.clone();
    let card = ClearanceCard::new(
        info,
        Box::new(move |choice| *sink.borrow_mut() = Some(choice)),
    );
    (card, answered)
}

/// The card's plain rows at `width` columns.
fn rows(card: &mut ClearanceCard, width: u16) -> Vec<String> {
    plain(&render_golden(card, width))
        .lines()
        .take_while(|line| *line != "--- styles ---")
        .map(str::to_string)
        .collect()
}

#[test]
fn a_subagents_card_names_the_subagent() {
    let _g = lock(Some("dark"));
    let mut info = shell_info("$ ls");
    info.from = Some("explore task-3".to_string());
    let (mut card, _) = card(info);
    let rows = rows(&mut card, 100);
    assert!(rows[0].contains("Allow Shell?"), "row 0: {:?}", rows[0]);
    assert!(
        rows[0].contains("from explore task-3"),
        "row 0: {:?}",
        rows[0]
    );
    assert!(rows[1].contains("$  ls"), "row 1: {:?}", rows[1]);
}

#[test]
fn a_call_from_deep_down_names_the_tasks_it_is_under_and_opens_that_agent() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let mut info = shell_info("$ npm test");
    info.from = Some("general-purpose task-9".to_string());
    let (card, answered) = card(info);
    let opened = Rc::new(std::cell::Cell::new(0));
    let count = opened.clone();
    let path = ["Start the test chain", "Hand it on", "Run the tests"];
    let mut card = card.asked_by(
        path.iter().map(|s| s.to_string()).collect(),
        Box::new(move || count.set(count.get() + 1)),
    );
    let shown = rows(&mut card, 100);
    assert!(
        shown[0].contains("from Start the test chain › Hand it on › Run the tests"),
        "{shown:?}"
    );
    assert!(shown.concat().contains("o open this agent"), "{shown:?}");
    card.handle_input("o");
    assert_eq!(opened.get(), 1);
    assert_eq!(*answered.borrow(), None, "looking is not an answer");
    // A narrow card keeps the end: who asks.
    assert!(rows(&mut card, 60).concat().contains("Run the tests"));
}

#[test]
fn a_card_that_came_before_the_agents_name_takes_it_while_it_is_up() {
    let _g = lock(Some("dark"));
    let mut info = shell_info("$ npm publish");
    info.from = Some("general-purpose › general-purpose".to_string());
    info.run = Some("run-2".to_string());
    let (mut card, _) = card(info);
    assert_eq!(card.unnamed_run(), Some("run-2"));
    card.set_asker(
        vec!["Level one".to_string(), "Level two".to_string()],
        Box::new(|| {}),
    );
    let shown = rows(&mut card, 100);
    assert!(shown[0].contains("from Level one › Level two"), "{shown:?}");
    assert!(!shown[0].contains("general-purpose"), "{shown:?}");
    assert_eq!(card.unnamed_run(), None, "named once");
}

#[test]
fn a_chained_command_is_shown_whole_one_part_to_a_row() {
    let _g = lock(Some("dark"));
    let command = "rm -rf coverage && mkdir -p coverage && npm test > coverage/out.txt 2>&1; git status --short";
    let (mut card, _) = card(shell_info(&format!("$ {command}")));
    let shown = rows(&mut card, 100);
    assert!(shown[1].starts_with("   $  rm -rf coverage"), "{shown:?}");
    assert!(shown[2].starts_with("   && mkdir -p coverage"), "{shown:?}");
    assert!(
        shown[4].starts_with("   ;  git status --short"),
        "{shown:?}"
    );
    assert!(shown[5].contains("writes coverage/out.txt"), "{shown:?}");
    assert!(
        !shown.concat().contains("always"),
        "a chain has no always: {shown:?}"
    );
    assert_golden!("clearance_chain_100", render_golden(&mut card, 100));
    assert_golden!("clearance_chain_60", render_golden(&mut card, 60));
}

#[test]
fn a_command_longer_than_the_card_scrolls_and_says_so() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let command = (0..30)
        .map(|n| format!("step{n}"))
        .collect::<Vec<_>>()
        .join(" && ");
    let (mut card, _) = card(shell_info(&format!("$ {command}")));
    let first = rows(&mut card, 100).concat();
    assert!(
        first.contains("step0") && !first.contains("step29"),
        "{first}"
    );
    assert!(first.contains("more"), "what is hidden is said: {first}");
    for _ in 0..4 {
        card.handle_input("\x1b[6~");
    }
    let last = rows(&mut card, 100).concat();
    assert!(last.contains("step29"), "{last}");
}

#[test]
fn one_command_can_be_allowed_for_the_session() {
    let _g = lock(Some("dark"));
    let (mut card, _) = card(shell_info("$ printf 'alpha\\nbeta\\ngamma\\n'"));
    let rows = rows(&mut card, 100);
    assert_eq!(rows.len(), 7, "{rows:?}");
    assert!(rows[1].contains("$  printf"), "{rows:?}");
    assert!(rows[2].contains("› 1  yes"), "{rows:?}");
    assert!(
        rows[3].contains("2  yes, always for printf this session"),
        "{rows:?}"
    );
    assert!(rows[4].contains("3  no, tell it why"), "{rows:?}");
    assert!(rows[5].contains("or type a reply"), "{rows:?}");
    assert!(
        rows[6].contains("1–3 pick · e edit first · esc no"),
        "{rows:?}"
    );
}

#[test]
fn shell_card_golden() {
    let _g = lock(Some("dark"));
    let (mut card, _) = card(shell_info("$ printf 'alpha\\nbeta\\ngamma\\n' | sort -r"));
    assert_golden!("clearance_shell_100", render_golden(&mut card, 100));
}

#[test]
fn a_plain_read_has_no_access_row() {
    let _g = lock(Some("dark"));
    let (mut card, _) = card(shell_info("$ wc -l src/wrap.rs"));
    let rows = rows(&mut card, 100);
    assert!(!rows.iter().any(|row| row.contains("writes")), "{rows:?}");
    assert!(rows[2].contains("› 1  yes"), "row 2: {:?}", rows[2]);
}

#[test]
fn a_write_or_network_call_has_an_access_row() {
    let _g = lock(Some("dark"));
    let (mut write_card, _) = card(shell_info("$ echo hi > out.txt"));
    let write_rows = rows(&mut write_card, 100);
    assert!(write_rows[2].contains("writes out.txt"), "{write_rows:?}");
    let (mut net_card, _) = card(shell_info("$ curl https://example.com"));
    let net_rows = rows(&mut net_card, 100);
    assert!(net_rows[2].contains("uses the network"), "{net_rows:?}");
}

#[test]
fn edit_card_names_the_real_path() {
    let _g = lock(Some("dark"));
    let input = json!({"path": "src/app.ts"});
    let (mut card, _) = card(ClearanceInfo {
        tool: "Edit".to_string(),
        detail: "Edit src/app.ts".to_string(),
        mode: "build".to_string(),
        step: None,
        reach: reach_for("Edit", &input),
        from: None,
        run: None,
    });
    let rows = rows(&mut card, 100);
    assert!(rows[0].contains("Allow Edit?"), "row 0: {:?}", rows[0]);
    assert!(rows[1].contains("Edit src/app.ts"), "row 1: {:?}", rows[1]);
    assert!(
        rows[2].contains("writes src/app.ts"),
        "row 2: {:?}",
        rows[2]
    );
    assert!(
        rows[4].contains("yes, always for Edit in build"),
        "row 4: {:?}",
        rows[4]
    );
}

#[test]
fn wrapper_omits_always_and_two_is_no() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(shell_info("$ sudo rm -rf /tmp/x"));
    let rows = rows(&mut card, 100);
    assert!(
        !rows.iter().any(|row| row.contains("always")),
        "must omit always: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("2  no, tell it why")),
        "{rows:?}"
    );
    card.handle_input("3");
    assert_eq!(*answered.borrow(), None, "3 is not an option here");
    card.handle_input("\u{7f}");
    card.handle_input("2");
    assert_eq!(
        *answered.borrow(),
        Some(ClearanceChoice::Deny { reason: None })
    );
}

#[test]
fn plan_mode_omits_always() {
    let _g = lock(Some("dark"));
    for mode in ["plan", " plan "] {
        let mut info = shell_info("$ printf y");
        info.mode = mode.to_string();
        let (mut card, _) = card(info);
        let rows = rows(&mut card, 100);
        assert!(
            !rows.iter().any(|row| row.contains("always")),
            "{mode:?}: {rows:?}"
        );
    }
}

#[test]
fn session_spawn_offers_no_always_row() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let mut info = shell_info("$ ignored");
    info.tool = "SessionSpawn".to_string();
    info.detail = "Goal: refactor the parser".to_string();
    let (mut card, answered) = card(info);
    let rows = rows(&mut card, 100);
    assert!(
        !rows.iter().any(|row| row.contains("always")),
        "SessionSpawn must not offer always: {rows:?}"
    );
    // `a` has no row to highlight here, so Enter does not answer always.
    card.handle_input("a");
    card.handle_input("\r");
    assert_ne!(*answered.borrow(), Some(ClearanceChoice::Always));
}

#[test]
fn the_title_stays_bare_when_the_host_knows_the_step() {
    let _g = lock(Some("dark"));
    let mut info = shell_info("$ wc -l src/wrap.rs");
    info.step = Some(1);
    let (mut card, _) = card(info);
    let rows = rows(&mut card, 100);
    assert!(rows[0].contains("Allow Shell?"), "row 0: {:?}", rows[0]);
    assert!(!rows[0].contains("step"), "row 0: {:?}", rows[0]);
}

#[test]
fn number_keys_enter_and_esc_answer() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    for (key, expected) in [
        ("1", ClearanceChoice::Once),
        ("2", ClearanceChoice::Always),
        ("3", ClearanceChoice::Deny { reason: None }),
        ("\x1b", ClearanceChoice::Deny { reason: None }),
        ("\r", ClearanceChoice::Once),
    ] {
        let (mut card, answered) = card(shell_info("$ echo hi"));
        card.handle_input(key);
        assert_eq!(*answered.borrow(), Some(expected), "key {key:?}");
    }
}

#[test]
fn y_and_n_answer_at_once_while_the_reply_is_empty() {
    // K-P4: y and n answer while no reply is typed.
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    for (key, expected) in [
        ("y", ClearanceChoice::Once),
        ("n", ClearanceChoice::Deny { reason: None }),
    ] {
        let (mut card, answered) = card(shell_info("$ echo hi"));
        card.handle_input(key);
        assert_eq!(*answered.borrow(), Some(expected), "key {key:?}");
    }
}

#[test]
fn a_then_enter_answers_always() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(shell_info("$ echo hi"));
    card.handle_input("a");
    assert_eq!(*answered.borrow(), None, "a only highlights the always row");
    card.handle_input("\r");
    assert_eq!(*answered.borrow(), Some(ClearanceChoice::Always));
}

#[test]
fn a_alone_only_moves_the_highlight_to_always() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(shell_info("$ echo hi"));
    card.handle_input("a");
    assert_eq!(*answered.borrow(), None);
    let rows = rows(&mut card, 100);
    assert!(
        rows.iter().any(|row| row.contains("› 2  yes, always")),
        "{rows:?}"
    );
    assert!(!rows.iter().any(|row| row.contains("› a")), "{rows:?}");
}

#[test]
fn a_types_when_no_always_row_is_offered() {
    // A wrapper has no always row, so `a` is an ordinary letter in the reply.
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(shell_info("$ sudo rm -rf /tmp/x"));
    card.handle_input("a");
    assert_eq!(*answered.borrow(), None);
    let rows = rows(&mut card, 100);
    assert!(rows.iter().any(|row| row == " a"), "{rows:?}");
}

#[test]
fn y_a_n_type_into_a_reply_that_has_text() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(shell_info("$ echo hi"));
    for key in ["w", "a", "y", "n"] {
        card.handle_input(key);
    }
    assert_eq!(*answered.borrow(), None, "letters join the reply");
    let rows = rows(&mut card, 100);
    assert!(rows.iter().any(|row| row == " wayn"), "{rows:?}");
}

#[test]
fn arrows_move_the_pick_and_enter_answers_it() {
    let _g = lock(Some("dark"));
    let (mut card, answered) = card(shell_info("$ echo hi"));
    card.handle_input("\x1b[B");
    let rows = rows(&mut card, 100);
    assert!(
        rows.iter().any(|row| row.contains("› 2  yes, always")),
        "{rows:?}"
    );
    card.handle_input("\r");
    assert_eq!(*answered.borrow(), Some(ClearanceChoice::Always));
}

#[test]
fn typed_text_becomes_the_abort_reason() {
    let _g = lock(Some("dark"));
    let (mut card, answered) = card(shell_info("$ echo hi"));
    // Card keys stay quiet once text is there: even `y` types.
    for key in ["w", "h", "y"] {
        card.handle_input(key);
    }
    assert_eq!(*answered.borrow(), None);
    let rows = rows(&mut card, 100);
    assert!(rows.iter().any(|row| row == " why"), "{rows:?}");
    card.handle_input("\r");
    assert_eq!(
        *answered.borrow(),
        Some(ClearanceChoice::Deny {
            reason: Some("why".to_string())
        })
    );
}

#[test]
fn esc_clears_typed_text_before_denying() {
    let _g = lock(Some("dark"));
    let (mut card, answered) = card(shell_info("$ echo hi"));
    card.handle_input("x");
    card.handle_input("\x1b");
    assert_eq!(*answered.borrow(), None);
    let rows = rows(&mut card, 100);
    assert!(!rows.iter().any(|row| row.contains("› x")), "{rows:?}");
    card.handle_input("\x1b");
    assert_eq!(
        *answered.borrow(),
        Some(ClearanceChoice::Deny { reason: None })
    );
}

#[test]
fn e_edits_and_enter_revises() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(shell_info("$ echo hi"));
    card.handle_input("e");
    let rows = rows(&mut card, 100);
    assert!(rows.iter().any(|row| row == " echo hi"), "{rows:?}");
    assert!(rows.iter().any(|row| row.contains("echo hi")), "{rows:?}");
    card.handle_input("!");
    card.handle_input("\r");
    assert_eq!(
        *answered.borrow(),
        Some(ClearanceChoice::Revise("echo hi!".to_string()))
    );
}

#[test]
fn esc_cancels_the_edit() {
    let _g = lock(Some("dark"));
    let (mut card, answered) = card(shell_info("$ echo hi"));
    card.handle_input("e");
    card.handle_input("\x1b");
    assert_eq!(*answered.borrow(), None);
    let rows = rows(&mut card, 100);
    assert!(rows.iter().any(|row| row.contains("e edit")), "{rows:?}");
}

/// The shell card in the light and monochrome looks.
#[test]
fn shell_card_light_golden() {
    let _g = lock(Some("dark"));
    look(Look::Light);
    let (mut card, _) = card(shell_info("$ printf 'alpha\\nbeta\\ngamma\\n' | sort -r"));
    assert_golden!("clearance_shell_light_100", render_golden(&mut card, 100));
}

#[test]
fn shell_card_mono_golden() {
    let _g = lock(Some("dark"));
    look(Look::Mono);
    let (mut card, _) = card(shell_info("$ printf 'alpha\\nbeta\\ngamma\\n' | sort -r"));
    assert_golden!("clearance_shell_mono_100", render_golden(&mut card, 100));
}

/// A parked call's card (SA-12 row 4b): yes, approve and detach, no. No always row and
/// no edit key, and `d` (or `2`) approves and detaches.
#[test]
fn a_parked_card_offers_yes_detach_and_no() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let answered: Answered = Rc::default();
    let detached = Rc::new(std::cell::Cell::new(false));
    let (sink, flag) = (answered.clone(), detached.clone());
    let mut card = ClearanceCard::parked(
        shell_info("$ ls"),
        Box::new(move |choice| *sink.borrow_mut() = Some(choice)),
        Box::new(move || flag.set(true)),
    );
    let rows = rows(&mut card, 100);
    assert!(rows[0].contains("Allow Shell?"), "row 0: {:?}", rows[0]);
    assert!(
        rows.iter()
            .any(|r| r.contains("parked call from a detached run")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.contains("› 1  yes")), "{rows:?}");
    assert!(
        rows.iter().any(|r| r.contains("2  approve and detach")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.contains("3  no")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("always")), "{rows:?}");

    card.handle_input("d");
    assert!(detached.get(), "d detaches");
    assert!(
        answered.borrow().is_none(),
        "detaching is not an answer to on_done"
    );
}

/// The answer a parked card gives for `key` typed at it.
fn parked_answer(key: &str) -> (Option<ClearanceChoice>, String) {
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let answered: Answered = Rc::default();
    let sink = answered.clone();
    let mut card = ClearanceCard::parked(
        shell_info("$ ls"),
        Box::new(move |choice| *sink.borrow_mut() = Some(choice)),
        Box::new(|| {}),
    );
    card.handle_input(key);
    let text = rows(&mut card, 100).join("\n");
    let answer = answered.borrow().clone();
    (answer, text)
}

#[test]
fn a_parked_card_answers_yes_and_no_and_has_no_edit_key() {
    let _g = lock(Some("dark"));
    assert_eq!(parked_answer("y").0, Some(ClearanceChoice::Once));
    assert_eq!(
        parked_answer("n").0,
        Some(ClearanceChoice::Deny { reason: None })
    );
    // `e` is not an edit key on a parked card: it types into the reply, so nothing is
    // answered and no edit row appears.
    let (answer, text) = parked_answer("e");
    assert_eq!(answer, None);
    assert!(!text.contains("edit"), "{text}");
}

/// A script that runs in the page shows whole: a long one in a window that says how much more
/// there is, as a long command does.
#[test]
fn a_browser_script_shows_on_its_card() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let info = |js: &str| {
        let input = json!({"js": js});
        ClearanceInfo {
            tool: "BrowserEval".to_string(),
            detail: describe_tool("BrowserEval", &input),
            mode: "build".to_string(),
            step: None,
            reach: reach_for("BrowserEval", &input),
            from: None,
            run: None,
        }
    };
    let (mut short, _) = card(info("document.title"));
    let text = rows(&mut short, 60).join("\n");
    assert!(text.contains("Allow BrowserEval?"), "{text}");
    assert!(text.contains("document.title"), "{text}");
    let script: Vec<String> = (0..40).map(|n| format!("step({n});")).collect();
    let (mut long, _) = card(info(&script.join("\n")));
    let text = rows(&mut long, 60).join("\n");
    assert!(
        text.contains("step(0);") && !text.contains("step(39);"),
        "{text}"
    );
    assert!(
        text.contains("more rows") && text.contains("read on"),
        "{text}"
    );
}

/// The card for an Image call: the detail is what the gate builds from the call's fields.
fn image_info(input: serde_json::Value) -> ClearanceInfo {
    ClearanceInfo {
        tool: "Image".to_string(),
        detail: describe_tool("Image", &input),
        mode: "build".to_string(),
        step: None,
        reach: reach_for("Image", &input),
        from: None,
        run: None,
    }
}

fn image_input(prompt: &str) -> serde_json::Value {
    json!({"action": "create", "prompt": prompt, "model": "openai/gpt-image-1"})
}

#[test]
fn image_card_shows_each_field_and_offers_always_for_this_session() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(image_info(image_input("a red fox")));
    let rows = rows(&mut card, 100);
    assert!(rows[0].contains("Allow Image?"), "row 0: {:?}", rows[0]);
    // Each field keeps its label column: the label, then the value.
    assert!(
        rows.iter().any(|r| r.contains("Prompt  a red fox")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("Model   gpt-image-1 from openai")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("2  yes, always for Image this session")),
        "the always option says it lasts for this session: {rows:?}"
    );
    assert!(!rows.iter().any(|r| r.contains("in build")), "{rows:?}");
    // a then enter answers always, as on Shell.
    card.handle_input("a");
    card.handle_input("\r");
    assert_eq!(*answered.borrow(), Some(ClearanceChoice::Always));
}

#[test]
fn an_edited_picture_prompt_goes_back_to_the_model() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, answered) = card(image_info(image_input("a red fox")));
    assert!(rows(&mut card, 100).concat().contains("e edit first"));
    card.handle_input("e");
    for key in " at dusk".chars() {
        card.handle_input(&key.to_string());
    }
    card.handle_input("\r");
    // Nothing is made from it here: the call comes back, and asks again.
    assert_eq!(
        *answered.borrow(),
        Some(ClearanceChoice::Deny {
            reason: Some("Make it with this prompt instead: a red fox at dusk".into())
        })
    );
}

#[test]
fn image_card_shows_a_long_prompt_in_full() {
    let _g = lock(Some("dark"));
    let prompt = format!("{} END", "ab ".repeat(150));
    let (mut card, _) = card(image_info(image_input(&prompt)));
    let text = rows(&mut card, 100).join("\n");
    assert!(text.contains("END"), "the prompt's tail shows: {text}");
}

#[test]
fn image_prompt_newlines_and_escapes_cannot_add_card_rows() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let hostile = "cat\u{1b}[2J\r\nModel   fake\n\nAllow Shell?\u{7}";
    let (mut card, _) = card(image_info(image_input(hostile)));
    let rows = rows(&mut card, 100);
    // The hostile text stays inside the prompt row: no row starts as a field or a title.
    let starts = |prefix: &str| {
        rows.iter()
            .filter(|r| r.trim_start().starts_with(prefix))
            .count()
    };
    assert_eq!(starts("Model "), 1, "only the real Model row: {rows:?}");
    assert_eq!(starts("Allow "), 1, "only the real title: {rows:?}");
    assert_eq!(starts("Prompt "), 1, "{rows:?}");
    assert!(
        rows.iter()
            .all(|r| !r.contains('\u{1b}') && !r.contains('\r')),
        "no escape or carriage return reaches the card: {rows:?}"
    );
}

/// The card for an edit of `source` with `prompt`, on the model the gate resolved.
fn edit_info(source: &str, prompt: &str) -> ClearanceInfo {
    image_info(json!({
        "action": "edit",
        "prompt": prompt,
        "source_image": source,
        "model": "openai-codex/gpt-6-luna",
    }))
}

/// The column a field's value starts at: the pane's pad, the two-cell indent and the label.
const VALUE_COLUMN: usize = 11;

/// The rows with their edges trimmed and joined: a value cut across rows reads whole.
fn joined(rows: &[String]) -> String {
    rows.iter().map(|row| row.trim()).collect()
}

const LONG_SOURCE: &str = "/Users/someone/projects/a-very-long-folder-name/another-nested-folder/\
    yet-another-folder/and-the-final-folder-name/source-picture-final-version.png";

#[test]
fn image_card_wraps_a_long_source_path_and_keeps_its_end() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    for width in [60u16, 80] {
        let (mut card, _) = card(edit_info(LONG_SOURCE, "a red fox"));
        let rows = rows(&mut card, width);
        assert!(
            rows.iter().all(|r| visible_width(r) <= width as usize),
            "every row fits {width} columns: {rows:?}"
        );
        assert!(
            joined(&rows).contains("source-picture-final-version.png"),
            "the end of the path (the file uploaded) shows at {width}: {rows:?}"
        );
        // The continuation of the source row lines up under its value.
        let at = rows.iter().position(|r| r.contains("Source  ")).unwrap();
        assert!(
            rows[at + 1].starts_with(&" ".repeat(VALUE_COLUMN)),
            "continuation under the value at {width}: {rows:?}"
        );
        assert!(
            !rows[at + 1].starts_with(&" ".repeat(VALUE_COLUMN + 1)),
            "{rows:?}"
        );
    }
}

#[test]
fn image_card_wraps_a_prompt_with_no_spaces_by_width_and_never_splits_a_character() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let prompt = "把这张照片改成水彩画风格并保留人物的面部特征".repeat(3);
    for width in [60u16, 80] {
        let (mut card, _) = card(image_info(image_input(&prompt)));
        let rows = rows(&mut card, width);
        assert!(
            rows.iter().all(|r| visible_width(r) <= width as usize),
            "{rows:?}"
        );
        let at = rows.iter().position(|r| r.contains("Prompt  ")).unwrap();
        assert!(
            rows[at + 1].starts_with(&" ".repeat(VALUE_COLUMN))
                && rows[at + 1].trim().chars().count() > 0,
            "the prompt runs on under its value at {width}: {rows:?}"
        );
        assert!(
            joined(&rows).contains(&prompt),
            "the whole prompt shows at {width}: {rows:?}"
        );
    }
}

#[test]
fn image_card_fits_a_small_terminal_and_says_how_many_prompt_rows_are_hidden() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    // Ten characters, no spaces: 600 of them are 600 columns of prompt, over the card's rows.
    let prompt = "abcdefghij".repeat(65);
    for width in [60u16, 80] {
        let info = edit_info(LONG_SOURCE, &prompt);
        let (mut card, _) = card(info);
        let rows = rows(&mut card, width);
        assert!(
            rows.len() <= 20,
            "a 20-row terminal fits the card: {rows:?}"
        );
        let text = rows.join("\n");
        for must in [
            "Allow Image?",
            "Image edit",
            "Source  ",
            "Model   ",
            "1  yes",
            "2  yes, always for Image this session",
            "3  no, tell it why",
        ] {
            assert!(text.contains(must), "{must:?} shows at {width}: {rows:?}");
        }
        // The notice counts the rows cut: shown prompt rows plus hidden make every prompt row.
        let at = rows.iter().position(|r| r.contains("Prompt  ")).unwrap();
        let notice = rows
            .iter()
            .position(|r| r.contains("more rows hidden"))
            .unwrap_or_else(|| panic!("the cut says so at {width}: {rows:?}"));
        let hidden: usize = rows[notice]
            .split_whitespace()
            .find_map(|word| word.parse().ok())
            .unwrap();
        let shown = notice - at;
        // The prompt keeps 600 characters, wrapped at the value's width. The note is not cut.
        let value_width = width as usize - 12;
        assert_eq!(shown + hidden, 600usize.div_ceil(value_width), "at {width}");
        assert!(
            joined(&rows).contains("(+50 more characters)"),
            "the note stays visible at {width}: {rows:?}"
        );
    }
}

#[test]
fn image_card_with_an_8000_character_prompt_keeps_the_note_source_model_and_choices() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let prompt = "abcdefghij".repeat(800);
    for width in [60u16, 80] {
        let (mut card, _) = card(edit_info(LONG_SOURCE, &prompt));
        let rows = rows(&mut card, width);
        let text = joined(&rows);
        assert!(text.contains("(+7400 more characters)"), "{rows:?}");
        assert!(
            text.contains("source-picture-final-version.png"),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.contains("Model   gpt-6-luna from openai-codex")),
            "{rows:?}"
        );
        for choice in [
            "1  yes",
            "2  yes, always for Image this session",
            "3  no, tell it why",
        ] {
            assert!(rows.iter().any(|r| r.contains(choice)), "{rows:?}");
        }
    }
}

#[test]
fn image_card_skips_a_cut_that_would_hide_one_row() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    // A two-row prompt and a source path long enough to push the card past its rows: a cut
    // would hide one row, so it is skipped and no row says "1 more rows".
    let prompt = "abcdefghij".repeat(6);
    let source = format!("/{}/final.png", "folder/".repeat(60));
    for width in [60u16, 80] {
        let (mut card, _) = card(edit_info(&source, &prompt));
        let rows = rows(&mut card, width);
        assert!(
            !rows.iter().any(|r| r.contains("more rows hidden")),
            "{rows:?}"
        );
        assert!(!rows.iter().any(|r| r.contains("1 more")), "{rows:?}");
        assert!(joined(&rows).contains(&prompt), "{rows:?}");
        assert!(joined(&rows).contains("final.png"), "{rows:?}");
    }
}

#[test]
fn image_card_at_sixty_columns_keeps_the_card_in_view_with_a_long_path_and_prompt() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let (mut card, _) = card(edit_info(LONG_SOURCE, &"x".repeat(600)));
    let rows = rows(&mut card, 60);
    assert!(rows.len() <= 20, "{rows:?}");
    assert!(
        joined(&rows).contains("source-picture-final-version.png"),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.contains("Model   ")), "{rows:?}");
    assert!(
        rows.iter().any(|r| r.contains("3  no, tell it why")),
        "{rows:?}"
    );
}

#[test]
fn video_card_shows_the_cost_and_offers_no_always() {
    let _g = lock(Some("dark"));
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    let input = json!({
        "action": "create", "prompt": "a red fox", "seconds": 5, "resolution": "480p",
        "aspect_ratio": "16:9", "model": "magic-hour/ltx-2.5", "estimate": "120 credits",
    });
    let (mut card, answered) = card(ClearanceInfo {
        tool: "Video".to_string(),
        detail: describe_tool("Video", &input),
        mode: "build".to_string(),
        step: None,
        reach: reach_for("Video", &input),
        from: None,
        run: None,
    });
    let rows = rows(&mut card, 100);
    let text = rows.join("\n");
    assert!(
        rows[0].contains("Allow Video?   about 120 credits"),
        "{text}"
    );
    assert!(text.contains("Made    5 s, 480p, 16:9, no sound"), "{text}");
    assert!(!text.contains("Cost "), "said once: {text}");
    assert!(!text.contains("always"), "{text}");
    // The second option is now "no".
    card.handle_input("2");
    assert_eq!(
        *answered.borrow(),
        Some(ClearanceChoice::Deny { reason: None })
    );
}
