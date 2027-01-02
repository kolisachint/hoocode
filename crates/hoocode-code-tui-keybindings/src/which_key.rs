//! The which-key popup: the leader keys and what each one does. It shows
//! once the leader has waited [`WHICH_KEY_DELAY`], so a quick chord never
//! flashes it. The rows come from the keymap, so a user's changes show.

use std::time::Duration;

use hoocode_code_tui_theme::theme;
use hoocode_tui_render::Component;

use crate::config::DEFAULT_LEADER;
use crate::hints::format_key_text;
use crate::keybindings::LeaderEntry;

/// How long a pending leader waits before the popup shows.
pub const WHICH_KEY_DELAY: Duration = Duration::from_millis(400);

/// The popup's groups, side by side: what each key does in a word or two. A
/// key bound to anything else is listed under `More` with its full description.
const GROUPS: [(&str, &[(&str, &str)]); 4] = [
    (
        "Tasks",
        &[
            ("app.tasks.go1", "go to"),
            ("app.tasks.main", "main chat"),
            ("app.tasks.stopAll", "stop all agents"),
            ("app.panel.focus", "show or hide"),
            ("app.scroll.search", "search"),
        ],
    ),
    (
        "Session",
        &[
            ("app.session.resume", "sessions"),
            ("app.session.changeDirectory", "folder"),
            ("app.clipboard.copyMessage", "copy reply"),
            ("app.settings.open", "settings"),
            ("app.scroll.focusNewest", "last block"),
        ],
    ),
    (
        "Prompt",
        &[
            ("app.editor.external", "editor"),
            ("app.input.voiceTranscribe", "voice"),
            ("app.message.followUp", "send after"),
            ("app.message.dequeue", "take back"),
            ("tui.input.newLine", "new line"),
        ],
    ),
    (
        "Model",
        &[
            ("app.model.cycleForward", "next"),
            ("app.thinking.cycleForward", "more effort"),
            ("app.mode.cycleBackward", "mode"),
            ("app.thinking.toggle", "thinking"),
            ("app.scroll.toggleAll", "open all"),
        ],
    ),
];

/// Actions the popup leaves out: the other numbers go with the first one, the
/// title names the full list, two are plain text editing, and a step back is the shifted key of its step
/// forward.
const UNLISTED: [&str; 13] = [
    "app.tasks.go2",
    "app.tasks.go3",
    "app.tasks.go4",
    "app.tasks.go5",
    "app.tasks.go6",
    "app.tasks.go7",
    "app.tasks.go8",
    "app.tasks.go9",
    "app.hotkeys.open",
    "app.model.cycleBackward",
    "app.thinking.cycleBackward",
    "tui.editor.yankPop",
    "tui.editor.redo",
];

/// The narrowest popup with four groups side by side, and with two.
const FOUR_WIDE: usize = 96;
const TWO_WIDE: usize = 50;

/// `text` cut to `max` characters, the last one `…` when it was cut.
fn fit(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The keys of `action`: the first one bound, and for the numbers all nine
/// (`1-9`) while they are the digits in order.
fn key_of(entries: &[LeaderEntry], action: &str) -> Option<String> {
    let key = |action: &str| {
        entries
            .iter()
            .find(|e| e.action == action)
            .map(|e| format_key_text(&e.key, false))
    };
    let first = key(action)?;
    if action == "app.tasks.go1" && first == "1" && key("app.tasks.go9").as_deref() == Some("9") {
        return Some("1-9".to_string());
    }
    Some(first)
}

/// One group's rows at `width`: its name, then a key and its words on each.
fn group_rows(title: &str, rows: &[(String, String)], width: usize) -> Vec<(String, usize)> {
    let t = theme();
    let key_w = rows
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0)
        .max(5);
    let mut out = vec![(t.fg("text", title), title.chars().count())];
    for (key, words) in rows {
        let words = fit(words, width.saturating_sub(key_w + 1));
        let pad = " ".repeat(key_w + 1 - key.chars().count());
        out.push((
            format!("{}{pad}{}", t.fg("accent", key), t.fg("muted", &words)),
            key_w + 1 + words.chars().count(),
        ));
    }
    out
}

/// The popup rows at `width` columns: the groups side by side, four, two or
/// one to a row, as many as fit. Empty when there are no entries.
pub fn which_key_rows(entries: &[LeaderEntry], width: usize) -> Vec<String> {
    let mut groups: Vec<(&str, Vec<(String, String)>)> = GROUPS
        .iter()
        .map(|(title, actions)| {
            let rows = actions
                .iter()
                .filter_map(|(action, words)| Some((key_of(entries, action)?, words.to_string())))
                .collect();
            (*title, rows)
        })
        .collect();
    let known = |action: &str| {
        UNLISTED.contains(&action)
            || GROUPS
                .iter()
                .any(|(_, actions)| actions.iter().any(|(id, _)| *id == action))
    };
    groups.push((
        "More",
        entries
            .iter()
            .filter(|e| !known(&e.action))
            .map(|e| (format_key_text(&e.key, false), e.description.clone()))
            .collect(),
    ));
    groups.retain(|(_, rows)| !rows.is_empty());
    let columns = match width {
        w if w >= FOUR_WIDE => 4,
        w if w >= TWO_WIDE => 2,
        _ => 1,
    };
    let cell = (width.saturating_sub(2) / columns).max(1);
    let mut out = Vec::new();
    for band in groups.chunks(columns) {
        let band: Vec<Vec<(String, usize)>> = band
            .iter()
            .map(|(title, rows)| group_rows(title, rows, cell.saturating_sub(2)))
            .collect();
        let tall = band.iter().map(Vec::len).max().unwrap_or(0);
        for at in 0..tall {
            let mut line = String::from("  ");
            let last = band.iter().rposition(|rows| at < rows.len()).unwrap_or(0);
            for rows in &band[..=last] {
                let (text, used) = rows
                    .get(at)
                    .map_or((String::new(), 0), |(text, used)| (text.clone(), *used));
                line.push_str(&text);
                line.push_str(&" ".repeat(cell.saturating_sub(used)));
            }
            out.push(line);
        }
    }
    out
}

/// The popup as a component, for a fixed list of entries.
pub struct WhichKeyPopup {
    entries: Vec<LeaderEntry>,
}

impl WhichKeyPopup {
    pub fn new(entries: Vec<LeaderEntry>) -> Self {
        Self { entries }
    }
}

impl Component for WhichKeyPopup {
    fn render(&mut self, width: u16) -> Vec<String> {
        which_key_rows(&self.entries, usize::from(width))
    }
}

/// The leader's name as the footer shows it: `Ctrl+X` (from the configured
/// leader, not a literal). Falls back to the default leader if it is empty.
pub fn leader_label(leader: &str) -> String {
    let leader = if leader.is_empty() {
        DEFAULT_LEADER
    } else {
        leader
    };
    format_key_text(leader, true)
}
