//! Port of `tree-selector.test.ts`, plus the tree case of
//! `picker-widths.test.ts`.

use hoocode_code_session::{FileEntry, SessionTreeNode};
use hoocode_code_tui_selectors::tree_selector::TreeSelectorComponent;
use hoocode_tui_keys::get_keybindings;
use hoocode_tui_render::Component;
use hoocode_tui_util::visible_width;
use serde_json::{json, Value};

use crate::support::lock;

/// Raw input for a tree verb, derived from its binding (they have moved
/// before; spelling the sequence out would keep passing on the old layout).
/// The bare letter bound to `id` (K-P4): the key is typed as itself.
fn bare_key(id: &str) -> String {
    // `lock()` installs the default app keybindings.
    let key = get_keybindings()
        .get_keys(id)
        .into_iter()
        .next()
        .unwrap_or_default();
    assert_eq!(
        key.chars().count(),
        1,
        "expected a bare letter for {id}, got {key}"
    );
    key
}

fn filter_default() -> String {
    bare_key("app.tree.filter.default")
}
fn filter_user_only() -> String {
    bare_key("app.tree.filter.userOnly")
}
fn filter_labeled_only() -> String {
    bare_key("app.tree.filter.labeledOnly")
}
fn alt_t() -> String {
    bare_key("app.tree.toggleLabelTimestamp")
}

const TS: &str = "2026-01-01T00:00:00.000Z";

fn entry(value: Value) -> FileEntry {
    serde_json::from_value(value).expect("a session entry")
}

fn user_message(id: &str, parent: Option<&str>, content: &str) -> FileEntry {
    entry(json!({
        "type": "message", "id": id, "parentId": parent, "timestamp": TS,
        "message": {"role": "user", "content": content, "timestamp": 0}
    }))
}

fn assistant(id: &str, parent: Option<&str>, content: Value, stop: &str) -> FileEntry {
    entry(json!({
        "type": "message", "id": id, "parentId": parent, "timestamp": TS,
        "message": {
            "role": "assistant", "content": content,
            "api": "anthropic-messages", "provider": "anthropic", "model": "claude-sonnet-4.5",
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": stop, "timestamp": 0
        }
    }))
}

fn assistant_message(id: &str, parent: Option<&str>, text: &str) -> FileEntry {
    assistant(id, parent, json!([{"type": "text", "text": text}]), "stop")
}

/// Tool calls only: hidden in the default view.
fn tool_call_only_assistant(id: &str, parent: Option<&str>) -> FileEntry {
    assistant(
        id,
        parent,
        json!([{"type": "toolCall", "id": format!("tc-{id}"), "name": "Read", "arguments": {"path": "test.ts"}}]),
        "toolUse",
    )
}

fn model_change(id: &str, parent: Option<&str>) -> FileEntry {
    entry(json!({
        "type": "model_change", "id": id, "parentId": parent, "timestamp": TS,
        "provider": "anthropic", "modelId": "claude-sonnet-4.5"
    }))
}

fn thinking_change(id: &str, parent: Option<&str>) -> FileEntry {
    entry(json!({
        "type": "thinking_level_change", "id": id, "parentId": parent, "timestamp": TS,
        "thinkingLevel": "high"
    }))
}

/// Parent links into a forest (`buildTree`).
fn build_tree(entries: Vec<FileEntry>) -> Vec<SessionTreeNode> {
    fn children_of(entries: &[FileEntry], parent: Option<&str>) -> Vec<SessionTreeNode> {
        entries
            .iter()
            .filter(|e| e.parent_id() == parent)
            .map(|e| SessionTreeNode {
                entry: e.clone(),
                children: children_of(entries, e.id()),
                label: None,
                label_timestamp: None,
            })
            .collect()
    }
    children_of(&entries, None)
}

fn selector(tree: &[SessionTreeNode], leaf: &str) -> TreeSelectorComponent {
    TreeSelectorComponent::new(tree, Some(leaf), 24, None, None)
}

fn selected(s: &TreeSelectorComponent) -> Option<String> {
    s.tree_list().borrow().selected_entry_id()
}

fn press(s: &mut TreeSelectorComponent, key: &str) {
    s.handle_input(key);
}

#[test]
fn focuses_nearest_visible_ancestor_when_the_leaf_is_a_model_change_with_a_sibling_branch() {
    let _g = lock();
    let tree = build_tree(vec![
        user_message("user-1", None, "hello"),
        assistant_message("asst-1", Some("user-1"), "hi"),
        user_message("user-2", Some("asst-1"), "active branch"),
        model_change("model-1", Some("user-2")),
        user_message("user-3", Some("asst-1"), "sibling branch"),
    ]);
    // user-2 (parent of model-1), not user-3 (the last row).
    assert_eq!(
        selected(&selector(&tree, "model-1")).as_deref(),
        Some("user-2")
    );
}

#[test]
fn focuses_nearest_visible_ancestor_when_the_leaf_is_a_thinking_level_change() {
    let _g = lock();
    let tree = build_tree(vec![
        user_message("user-1", None, "hello"),
        assistant_message("asst-1", Some("user-1"), "hi"),
        user_message("user-2", Some("asst-1"), "active branch"),
        thinking_change("thinking-1", Some("user-2")),
        user_message("user-3", Some("asst-1"), "sibling branch"),
    ]);
    assert_eq!(
        selected(&selector(&tree, "thinking-1")).as_deref(),
        Some("user-2")
    );
}

fn branching_pair() -> Vec<SessionTreeNode> {
    build_tree(vec![
        user_message("user-1", None, "hello"),
        assistant_message("asst-1", Some("user-1"), "hi"),
        user_message("user-2", Some("asst-1"), "active branch"),
        assistant_message("asst-2", Some("user-2"), "response"),
        user_message("user-3", Some("asst-1"), "sibling branch"),
    ])
}

#[test]
fn switches_to_the_nearest_visible_user_message_on_the_user_only_filter() {
    let _g = lock();
    let tree = branching_pair();
    let mut s = selector(&tree, "asst-2");
    assert_eq!(selected(&s).as_deref(), Some("asst-2"));
    press(&mut s, &filter_user_only());
    // The parent user message, not user-3.
    assert_eq!(selected(&s).as_deref(), Some("user-2"));
}

#[test]
fn returns_to_the_nearest_visible_ancestor_when_switching_back_to_default() {
    let _g = lock();
    let tree = branching_pair();
    let mut s = selector(&tree, "asst-2");
    press(&mut s, &filter_user_only());
    assert_eq!(selected(&s).as_deref(), Some("user-2"));
    press(&mut s, &filter_default());
    assert_eq!(selected(&s).as_deref(), Some("user-2"));
}

fn labeled_pair(first: &str) -> Vec<SessionTreeNode> {
    use chrono::TimeZone;
    let mut tree = build_tree(vec![
        user_message("user-1", None, first),
        assistant_message("asst-1", Some("user-1"), "hi"),
    ]);
    let at = chrono::Local
        .with_ymd_and_hms(2026, 3, 28, 14, 32, 0)
        .unwrap()
        .with_timezone(&chrono::Utc);
    tree[0].label = Some("checkpoint".into());
    tree[0].label_timestamp = Some(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    tree
}

fn list_render(s: &mut TreeSelectorComponent) -> String {
    // The console chrome draws the rows now; strip the frame for content asserts.
    hoocode_tui_util::strip_vt_control_characters(&s.render(200).join("\n"))
}

#[test]
fn toggles_label_timestamps_for_labeled_nodes() {
    let _g = lock();
    let tree = labeled_pair("hello");
    let mut s = selector(&tree, "asst-1");
    let render = list_render(&mut s);
    assert!(render.contains("[checkpoint]"));
    assert!(!render.contains("3/28 14:32"));
    assert!(!render.contains("[+label time]"));

    press(&mut s, &alt_t());
    let render = list_render(&mut s);
    assert!(render.contains("3/28 14:32"));
    assert!(render.contains("· timestamps"));
}

#[test]
fn an_agents_report_is_not_called_yours() {
    let _g = lock();
    let report = format!(
        "\u{203a} \u{25cf} general-purpose#1  Review checkout and stock \u{b7} done \u{b7} muse-ember-1.1\n  call_{0}|fc_{0} \u{b7} resume_task_id: general-purpose#1 \u{b7} full result below\n",
        "01a2d53e72aa7546999c1195e96af869"
    );
    let tree = build_tree(vec![
        user_message("user-1", None, "review the shop"),
        assistant_message("asst-1", Some("user-1"), "three agents run"),
        user_message("user-2", Some("asst-1"), &report),
    ]);
    let mut s = selector(&tree, "user-2");
    let render = list_render(&mut s);
    assert!(
        render.contains("Report  Review checkout and stock \u{b7} done"),
        "{render}"
    );
    press(&mut s, &filter_user_only());
    assert!(!list_render(&mut s).contains("Review checkout"));
    assert!(list_render(&mut s).contains("review the shop"));
}

#[test]
fn a_wide_tree_shows_the_picked_message_and_a_running_job_has_no_end() {
    let _g = lock();
    let long = "All three reviews are complete and no file was edited. ".repeat(12);
    let call = json!([{"type": "toolCall", "id": "c1", "name": "Shell",
        "arguments": {"command": "sh scripts/slow-suite.sh"}}]);
    let started = entry(
        json!({"type": "message", "id": "res-1", "parentId": "asst-1",
        "timestamp": "2026-01-01T00:00:00.000Z",
        "message": {"role": "toolResult", "toolCallId": "c1", "toolName": "Shell",
            "content": [{"type": "text", "text": "Started background job job-1."}],
            "details": {"jobId": "job-1"}, "isError": false, "timestamp": 0}}),
    );
    let tree = build_tree(vec![
        user_message("user-1", None, "review the shop"),
        assistant("asst-1", Some("user-1"), call, "toolUse"),
        started,
        assistant_message("asst-2", Some("res-1"), &long),
    ]);
    let mut s = selector(&tree, "asst-2");
    let shown = hoocode_tui_util::strip_vt_control_characters(&s.render(120).join("\n"));
    assert!(shown.contains("slow-suite.sh  background"), "{shown}");
    let told = shown.matches("reviews are").count();
    assert!(told > 3, "the message goes on beside the list: {shown}");
    let narrow = hoocode_tui_util::strip_vt_control_characters(&s.render(60).join("\n"));
    assert!(narrow.matches("reviews are").count() <= 2, "{narrow}");
}

#[test]
fn types_an_uppercase_letter_into_the_search_instead_of_firing_a_verb() {
    // shift+letter verbs arrived as the bare uppercase letter on legacy
    // terminals, so searching for "TODO" toggled timestamps.
    let _g = lock();
    let tree = labeled_pair("TODO ship it");
    let mut s = selector(&tree, "asst-1");
    press(&mut s, "/");
    for ch in ["T", "L"] {
        press(&mut s, ch);
    }
    let render = list_render(&mut s);
    assert!(!s.is_editing_label());
    assert!(!render.contains("· timestamps"));
    assert!(!render.contains("3/28 14:32"));
}

#[test]
fn preserves_selection_when_switching_to_an_empty_labeled_filter_and_back() {
    let _g = lock();
    let tree = build_tree(vec![
        user_message("user-1", None, "hello"),
        assistant_message("asst-1", Some("user-1"), "hi"),
        user_message("user-2", Some("asst-1"), "bye"),
        assistant_message("asst-2", Some("user-2"), "goodbye"),
    ]);
    let mut s = selector(&tree, "asst-2");
    assert_eq!(selected(&s).as_deref(), Some("asst-2"));
    press(&mut s, &filter_labeled_only());
    assert_eq!(selected(&s), None);
    press(&mut s, &filter_default());
    assert_eq!(selected(&s).as_deref(), Some("asst-2"));
}

#[test]
fn preserves_selection_through_multiple_empty_filter_switches() {
    let _g = lock();
    let tree = build_tree(vec![
        user_message("user-1", None, "hello"),
        assistant_message("asst-1", Some("user-1"), "hi"),
    ]);
    let mut s = selector(&tree, "asst-1");
    assert_eq!(selected(&s).as_deref(), Some("asst-1"));
    press(&mut s, &filter_labeled_only());
    assert_eq!(selected(&s), None);
    press(&mut s, &filter_labeled_only()); // toggles back to default
    assert_eq!(selected(&s).as_deref(), Some("asst-1"));
    press(&mut s, &filter_labeled_only());
    assert_eq!(selected(&s), None);
    press(&mut s, &filter_default());
    assert_eq!(selected(&s).as_deref(), Some("asst-1"));
}

const UP: &str = "\x1b[A";
const DOWN: &str = "\x1b[B";
const HOME: &str = "\x1b[H";
const LEFT: &str = "\x1b[D";
const RIGHT: &str = "\x1b[C";

/// user-1 … asst-2, which branches into A (user-3a … asst-4a, active) and
/// B (user-3b … user-4b).
fn branching_tree() -> Vec<SessionTreeNode> {
    build_tree(vec![
        user_message("user-1", None, "first message"),
        assistant_message("asst-1", Some("user-1"), "response 1"),
        user_message("user-2", Some("asst-1"), "second message"),
        assistant_message("asst-2", Some("user-2"), "response 2"),
        user_message("user-3a", Some("asst-2"), "branch A start"),
        assistant_message("asst-3a", Some("user-3a"), "branch A response"),
        user_message("user-4a", Some("asst-3a"), "branch A deep"),
        assistant_message("asst-4a", Some("user-4a"), "branch A leaf"),
        user_message("user-3b", Some("asst-2"), "branch B start"),
        assistant_message("asst-3b", Some("user-3b"), "branch B response"),
        user_message("user-4b", Some("asst-3b"), "branch B deep"),
    ])
}

/// Press each key and check where the selection lands.
fn walk(s: &mut TreeSelectorComponent, steps: &[(&str, &str)]) {
    for (i, (key, expected)) in steps.iter().enumerate() {
        press(s, key);
        assert_eq!(selected(s).as_deref(), Some(*expected), "step {i}");
    }
}

#[test]
fn right_unfolds_a_folded_node_then_jumps_segments_when_unfolded() {
    let _g = lock();
    let tree = branching_tree();
    let mut s = selector(&tree, "asst-4a");
    walk(
        &mut s,
        &[
            (LEFT, "user-3a"),
            (LEFT, "user-3a"), // fold
            (DOWN, "user-3b"), // children hidden
            (UP, "user-3a"),
            (RIGHT, "user-3a"), // unfold
            (DOWN, "asst-3a"),  // children back
            (LEFT, "user-3a"),
            (RIGHT, "asst-4a"), // segment jump to the leaf
        ],
    );
}

#[test]
fn h_and_l_fold_and_unfold_like_the_arrows() {
    let _g = lock();
    let tree = branching_tree();
    let mut s = selector(&tree, "asst-4a");
    walk(
        &mut s,
        &[
            ("h", "user-3a"),
            ("h", "user-3a"),
            ("l", "user-3a"),
            ("l", "asst-4a"),
        ],
    );
}

#[test]
fn folding_the_root_hides_the_subtree_and_a_nested_fold_survives_unfolding() {
    let _g = lock();
    let tree = branching_tree();
    let mut s = selector(&tree, "asst-4a");
    walk(
        &mut s,
        &[
            (LEFT, "user-3a"),
            (LEFT, "user-3a"),  // fold user-3a
            (LEFT, "user-1"),   // folded → root
            (LEFT, "user-1"),   // fold user-1
            (DOWN, "user-1"),   // the only visible row
            (RIGHT, "user-1"),  // unfold user-1
            (RIGHT, "user-3a"), // segment jump; user-3a still folded
            (DOWN, "user-3b"),
        ],
    );
}

#[test]
fn folds_and_navigates_on_a_non_active_branch() {
    let _g = lock();
    let tree = branching_tree();
    let mut s = selector(&tree, "asst-4a");
    let found = (0..20).any(|_| {
        press(&mut s, DOWN);
        selected(&s).as_deref() == Some("user-3b")
    });
    assert!(found);
    walk(
        &mut s,
        &[
            (RIGHT, "user-4b"),
            (LEFT, "user-3b"),
            (LEFT, "user-3b"), // fold
            (LEFT, "user-1"),
        ],
    );
}

#[test]
fn folds_and_navigates_with_multiple_roots() {
    let _g = lock();
    let tree = build_tree(vec![
        user_message("user-1", None, "first root"),
        assistant_message("asst-1", Some("user-1"), "response 1"),
        user_message("user-2", None, "second root"),
        assistant_message("asst-2", Some("user-2"), "response 2"),
    ]);
    let mut s = selector(&tree, "asst-1");
    assert_eq!(selected(&s).as_deref(), Some("asst-1"));
    walk(
        &mut s,
        &[
            (LEFT, "user-1"),
            (LEFT, "user-1"), // fold
            (DOWN, "user-2"),
            (RIGHT, "asst-2"),
            (LEFT, "user-2"),
            (LEFT, "user-2"), // fold
            (LEFT, "user-2"), // a folded root stays
        ],
    );
}

#[test]
fn folding_the_root_hides_descendants_behind_filtered_out_entries() {
    let _g = lock();
    let tree = build_tree(vec![
        user_message("user-1", None, "hello"),
        tool_call_only_assistant("tool-asst-1", Some("user-1")),
        user_message("user-2", Some("tool-asst-1"), "follow up"),
        assistant_message("asst-2", Some("user-2"), "response"),
    ]);
    let mut s = selector(&tree, "asst-2");
    walk(
        &mut s,
        &[(LEFT, "user-1"), (LEFT, "user-1"), (DOWN, "user-1")],
    );
}

fn navigate_to(s: &mut TreeSelectorComponent, id: &str) -> Option<String> {
    // Home first: the cursor clamps at the ends, so the search below starts at the top.
    press(s, HOME);
    let mut current = None;
    for _ in 0..20 {
        press(s, DOWN);
        current = selected(s);
        if current.as_deref() == Some(id) {
            break;
        }
    }
    current
}

#[test]
fn search_resets_fold_state() {
    let _g = lock();
    let tree = branching_tree();
    let mut s = selector(&tree, "asst-4a");
    press(&mut s, LEFT);
    press(&mut s, LEFT); // fold user-3a
    press(&mut s, DOWN);
    assert_eq!(selected(&s).as_deref(), Some("user-3b"));

    press(&mut s, "/"); // typing mode
    press(&mut s, "b"); // search resets folds
    press(&mut s, "\x1b"); // clear the search

    assert_eq!(navigate_to(&mut s, "user-3a").as_deref(), Some("user-3a"));
    press(&mut s, DOWN);
    assert_eq!(selected(&s).as_deref(), Some("asst-3a"));
}

#[test]
fn filter_mode_change_resets_fold_state() {
    let _g = lock();
    let tree = branching_tree();
    let mut s = selector(&tree, "asst-4a");
    press(&mut s, LEFT);
    press(&mut s, LEFT); // fold user-3a
    press(&mut s, &filter_user_only());
    press(&mut s, &filter_default());

    assert_eq!(navigate_to(&mut s, "user-3a").as_deref(), Some("user-3a"));
    press(&mut s, DOWN);
    assert_eq!(selected(&s).as_deref(), Some("asst-3a"));
}

#[test]
fn fills_the_selected_row_to_the_full_width() {
    let _g = lock();
    let tree = build_tree(vec![
        user_message("user-1", None, "hello"),
        assistant_message("asst-1", Some("user-1"), "hi"),
    ]);
    let mut s = selector(&tree, "asst-1");
    let width = 120;
    let rendered = s.render(width);
    // Exactly one row carries the selection marker: the console paints its
    // band full width (the golden's styles section locks the background).
    let marked: Vec<&String> = rendered.iter().filter(|l| picked(l)).collect();
    assert_eq!(marked.len(), 1);
    assert_eq!(visible_width(marked[0]), width as usize);
}

/// A list row with the pick marker (the input row carries no ` › `).
fn picked(line: &str) -> bool {
    line.contains('›') && !hoocode_tui_util::strip_vt_control_characters(line).contains("filter")
}

/// picker-widths.test.ts: "session tree fits within %i columns and fills
/// its selected row".
#[test]
fn session_tree_fits_within_the_width_and_fills_its_selected_row() {
    let _g = lock();
    const LONG: &str = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore";
    let tree = build_tree(vec![
        user_message("user-1", None, LONG),
        assistant_message("asst-1", Some("user-1"), LONG),
    ]);
    for width in [40u16, 80, 160] {
        let mut s = selector(&tree, "asst-1");
        let lines = s.render(width);
        for line in &lines {
            assert!(
                visible_width(line) <= width as usize,
                "{} > {width}: {line}",
                visible_width(line)
            );
        }
        // The selected row fills its width with the selection band.
        let marked: Vec<&String> = lines.iter().filter(|l| picked(l)).collect();
        assert_eq!(marked.len(), 1);
        assert_eq!(visible_width(marked[0]), width as usize);
    }
}

/// The key-hint row fits the width (spec §3): the move item drops first,
/// then middle items; the cancel key never drops, and `…` truncates the
/// last item only when nothing else fits.
#[test]
fn key_hints_drop_whole_items_when_the_width_is_short() {
    let _g = lock();
    let tree = branching_pair();
    let mut s = selector(&tree, "asst-2");
    let hint_row = |lines: Vec<String>| {
        lines
            .into_iter()
            .map(|l| hoocode_tui_util::strip_vt_control_characters(&l))
            .find(|l| l.contains("esc close"))
            .expect("the key hints render")
    };
    let narrow = hint_row(s.render(40));
    assert!(visible_width(&narrow) <= 40, "{narrow:?}");
    assert!(!narrow.contains("..."), "{narrow:?}");
    assert!(!narrow.contains("move"), "{narrow:?}");
    assert!(narrow.contains("esc close"), "{narrow:?}");
    assert!(!narrow.contains("timestamps"), "{narrow:?}");

    let wide = hint_row(s.render(160));
    assert!(
        wide.contains("move") && wide.contains("f1 more"),
        "{wide:?}"
    );
}

/// At ten columns every row still fits its width, and the hint row keeps
/// a whole item (or is cut to `…`).
#[test]
fn narrow_console_cuts_the_hint_foot_first() {
    let _g = lock();
    let tree = branching_pair();
    let mut s = selector(&tree, "asst-2");
    let lines = s.render(10);
    for line in &lines {
        assert!(visible_width(line) <= 10, "{line:?}");
    }
    let foot = lines.last().expect("a foot row");
    let plain = hoocode_tui_util::strip_vt_control_characters(foot);
    assert!(plain.contains("move") || plain.contains("…"), "{plain:?}");
}

fn tool_result(id: &str, parent: &str, call: &str, name: &str, rest: Value) -> FileEntry {
    let mut message = json!({
        "role": "toolResult", "toolCallId": call, "toolName": name, "isError": false,
        "content": [{"type": "text", "text": "ok"}], "timestamp": 0
    });
    for (key, value) in rest.as_object().expect("an object") {
        message[key] = value.clone();
    }
    entry(json!({
        "type": "message", "id": id, "parentId": parent, "timestamp": TS, "message": message
    }))
}

/// A tool call looks as it does in the chat, and says how it ended; the
/// session's own words are the chat's (`You`, `Reply`).
#[test]
fn the_tree_speaks_as_the_chat_does() {
    let _g = lock();
    let calls = json!([
        {"type": "toolCall", "id": "c1", "name": "Read", "arguments": {"path": "src/cart.ts"}},
        {"type": "toolCall", "id": "c2", "name": "Edit", "arguments": {"path": "src/cart.ts"}},
        {"type": "toolCall", "id": "c3", "name": "Shell", "arguments": {"command": "ls src test && cat src/tax.ts"}},
        {"type": "toolCall", "id": "c4", "name": "Shell", "arguments": {
            "command": "node -e \"console.error('a long message about the failed check')\" && echo done"}},
    ]);
    let tree = build_tree(vec![
        user_message("u1", None, "The checkout total is wrong. Fix it."),
        assistant("a1", Some("u1"), calls, "toolUse"),
        tool_result("t1", "a1", "c1", "Read", json!({})),
        tool_result(
            "t2",
            "t1",
            "c2",
            "Edit",
            json!({"details": {"diff": "-old\n+new\n+more\n"}}),
        ),
        tool_result("t3", "t2", "c3", "Shell", json!({})),
        tool_result(
            "t4",
            "t3",
            "c4",
            "Shell",
            json!({
                "isError": true,
                "content": [{"type": "text", "text": "no\nCommand exited with code 1"}]
            }),
        ),
        assistant_message("a2", Some("t4"), "The total is fixed."),
    ]);
    for width in [100, 60] {
        let name = format!("tree_words_{width}");
        hoocode_tui_render::assert_golden!(
            &name,
            hoocode_tui_render::golden::render_golden(&mut selector(&tree, "a2"), width)
        );
    }
}
