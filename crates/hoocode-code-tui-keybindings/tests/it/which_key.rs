//! The which-key popup: its rows fit the width, its keys stand in groups, its
//! goldens, and its entries come from the keymap (a user's leader keys show).

use hoocode_code_tui_keybindings::{
    format_key_text, leader_label, which_key_rows, AppKeybindingsManager, LeaderEntry,
    WhichKeyPopup,
};
use hoocode_tui_render::golden::render_golden;
use hoocode_tui_render::{assert_golden, Component};

fn entry(key: &str, action: &str, description: &str) -> LeaderEntry {
    LeaderEntry {
        key: key.into(),
        action: action.into(),
        description: description.into(),
    }
}

fn fixture() -> Vec<LeaderEntry> {
    vec![
        entry("/", "app.scroll.search", "Search the transcript"),
        entry("b", "app.thinking.toggle", "Toggle thinking blocks"),
        entry("e", "app.editor.external", "Open external editor"),
        entry("m", "app.model.cycleForward", "Cycle to next model"),
    ]
}

/// The theme the golden uses (dark, truecolor), as the other goldens set it.
fn setup() {
    std::env::set_var("COLORTERM", "truecolor");
    hoocode_code_tui_theme::init_theme(Some("dark"), false);
}

#[test]
fn no_entries_gives_no_rows() {
    setup();
    assert!(which_key_rows(&[], 80).is_empty());
}

#[test]
fn every_row_fits_the_width() {
    setup();
    for width in [12, 24, 40, 60, 80, 120] {
        for row in which_key_rows(&fixture(), width) {
            let plain = hoocode_tui_util::strip_vt_control_characters(&row);
            assert!(
                plain.chars().count() <= width,
                "width {width}: {plain:?} is too wide"
            );
        }
    }
}

fn plain_rows(entries: &[LeaderEntry], width: usize) -> Vec<String> {
    which_key_rows(entries, width)
        .iter()
        .map(|row| {
            hoocode_tui_util::strip_vt_control_characters(row)
                .trim_end()
                .to_string()
        })
        .collect()
}

#[test]
fn the_keys_stand_in_four_groups() {
    setup();
    let entries = AppKeybindingsManager::default().leader_entries();
    let rows = plain_rows(&entries, 100);
    for name in ["Tasks", "Session", "Prompt", "Model"] {
        assert!(rows[0].contains(name), "{rows:?}");
    }
    assert!(rows[1].starts_with("  1-9   go to"), "{rows:?}");
    assert!(rows[1].contains("h     sessions"), "{rows:?}");
    assert_eq!(rows.len(), 6, "{rows:?}");
    // A key the person bound to something else is listed in full below.
    let keys = AppKeybindingsManager::from_json_str(
        r#"{"bindings": [{"context": "Prompt", "bindings": {"ctrl+x q": "app.exit"}}]}"#,
    );
    let own = plain_rows(&keys.leader_entries(), 100);
    assert_eq!(own[6], "  More", "{own:?}");
    assert!(own[7].starts_with("  q "), "{own:?}");
    // The other direction of a step is the shifted key: not listed again.
    assert!(
        !rows.iter().any(|row| row.contains("previous model")),
        "{rows:?}"
    );
}

#[test]
fn the_default_popup_goldens() {
    setup();
    let mut popup = WhichKeyPopup::new(AppKeybindingsManager::default().leader_entries());
    for width in [100, 60] {
        assert_golden!(
            &format!("which_key_default_{width}"),
            render_golden(&mut popup, width)
        );
    }
}

#[test]
fn the_popup_golden_at_60_columns() {
    setup();
    let mut popup = WhichKeyPopup::new(fixture());
    let rendered = render_golden(&mut popup, 60);
    assert_golden!("which_key_popup_60", rendered);
}

#[test]
fn the_popup_follows_the_users_leader_keys() {
    setup();
    let keys = AppKeybindingsManager::from_json_str(
        r#"{"leader": "ctrl+g", "bindings": [{"context": "Prompt", "bindings": {
            "ctrl+g z": "app.hotkeys.open",
            "ctrl+g m": null
        }}]}"#,
    );
    assert!(keys.warnings().is_empty(), "{:?}", keys.warnings());
    let entries = keys.leader_entries();
    assert!(
        entries
            .iter()
            .any(|e| e.key == "z" && e.description == "Show keyboard shortcuts"),
        "{entries:?}"
    );
    assert!(
        entries.iter().all(|e| e.key != "m"),
        "a null binding leaves the key out: {entries:?}"
    );
    assert_eq!(leader_label(keys.leader().id()), "Ctrl+G");
}

#[test]
fn a_leader_entry_with_no_description_shows_its_action_id() {
    setup();
    let keys = AppKeybindingsManager::from_json_str(
        r#"{"bindings": [{"context": "Prompt", "bindings": {"ctrl+x q": "app.unknown.thing"}}]}"#,
    );
    let entries = keys.leader_entries();
    assert!(
        entries
            .iter()
            .any(|e| e.key == "q" && e.description == "app.unknown.thing"),
        "{entries:?}"
    );
}

#[test]
fn a_sequence_reads_with_a_space_in_hints() {
    assert_eq!(format_key_text("ctrl+x m", true), "Ctrl+X m");
    assert_eq!(format_key_text("ctrl+x m", false), "ctrl+x m");
    assert_eq!(
        format_key_text("ctrl+x m/ctrl+x n", true),
        "Ctrl+X m/Ctrl+X n"
    );
    assert_eq!(format_key_text("/", false), "/");
}

#[test]
fn the_popup_component_renders_the_same_rows() {
    setup();
    let mut popup = WhichKeyPopup::new(fixture());
    let lines = popup.render(60);
    assert_eq!(lines, which_key_rows(&fixture(), 60));
}
