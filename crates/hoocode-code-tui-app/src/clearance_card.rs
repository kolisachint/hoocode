//! The permission ("clearance") card, a blocking pane in the prompt's slot
//! (declutter spec, Dialogs): a yellow `Allow Shell?` chip, the `$ command`
//! row, an `access:` row only when the call writes, uses the network or
//! pipes, then numbered options (`1 yes`, `2 yes, always for <program> this
//! session`, `3 no, tell it why`), the reply row and the hint row (`1–3 pick ·
//! e edit first · or type a reply`: `a` still highlights the always row). `1`/`2`/`3`
//! pick, `e` edits the command first, and every other letter types a reply
//! that `enter` sends as the denial's reason. While the reply is empty, `y`
//! answers yes and `n` no at once (the hint does not list them); `a` only moves the highlight to the always
//! row, and `enter` confirms it. With no always row, `a` types like any letter.
//!
//! `e edit first` cannot run inside the gate (the call's arguments are
//! fixed), so `enter` denies the original call and the host sends the edited
//! text as the next message instead; the agent then runs the revised command
//! (asking again when it still needs clearance).

use hoocode_code_permissions::{
    is_always_wrapper, shell_program, ClearanceChoice, ClearanceInfo, IMAGE_PROMPT_LABEL,
};
use hoocode_code_tui_keybindings::key_hint_text;
use hoocode_code_tui_widgets::pane::{fit_hint_line, input_line, wrap_text, Chip, Pane, PaneStyle};
use hoocode_tui_components::Input;
use hoocode_tui_keys::{get_keybindings, matches_key};
use hoocode_tui_ratatui::{Line, Span};
use hoocode_tui_render::Component;
use hoocode_tui_util::visible_width;

/// What the card answers with (the gate's [`ClearanceChoice`], sent on).
pub type ClearanceAnswer = Box<dyn FnOnce(ClearanceChoice)>;

/// The most rows an Image or Video card takes. Past it the prompt gives up rows, so a 20-row terminal
/// keeps the action, the fields and the choices, with three rows of transcript and the status line.
const IMAGE_CARD_ROWS: usize = 16;

/// The columns of an Image field's label (`Prompt  `, `Source  `): the value starts after it.
const FIELD_LABEL_COLUMNS: usize = 8;

/// The clearance card in the editor's slot, focused while it waits.
pub struct ClearanceCard {
    info: ClearanceInfo,
    reply: String,
    editing: bool,
    edit: Input,
    /// The highlighted option (0 is `yes`).
    selected: usize,
    focused: bool,
    on_done: Option<ClearanceAnswer>,
    /// A parked call of a detached run (SA-12 row 4b): rows yes, approve and detach, no.
    parked: bool,
    /// Runs when the parked call's "approve and detach" row is chosen.
    on_detach: Option<Box<dyn FnOnce()>>,
}

impl ClearanceCard {
    /// The card for `info`; `on_done` answers the gate exactly once.
    pub fn new(info: ClearanceInfo, on_done: ClearanceAnswer) -> Self {
        Self {
            info,
            reply: String::new(),
            editing: false,
            edit: Input::new(),
            selected: 0,
            focused: false,
            on_done: Some(on_done),
            parked: false,
            on_detach: None,
        }
    }

    /// The card for a call a detached run parked. Its answer is `on_done` (yes or no,
    /// as a [`ClearanceChoice`]); `on_detach` runs for the "approve and detach" row. The
    /// card has no always row and no edit key: the call's arguments are fixed.
    pub fn parked(
        info: ClearanceInfo,
        on_done: ClearanceAnswer,
        on_detach: Box<dyn FnOnce()>,
    ) -> Self {
        let mut card = Self::new(info, on_done);
        card.parked = true;
        card.on_detach = Some(on_detach);
        card
    }

    fn done(&mut self, choice: ClearanceChoice) {
        if let Some(answer) = self.on_done.take() {
            answer(choice);
        }
    }

    /// `Allow Shell?`
    fn title(&self) -> String {
        format!("Allow {}?", self.info.tool)
    }

    /// The facts after the chip: the subagent that asks, when one does.
    fn facts(&self) -> Option<String> {
        if self.parked {
            return Some("parked call from a detached run".to_string());
        }
        self.info
            .from
            .as_ref()
            .map(|from| format!("asked by {from}"))
    }

    /// The program the `always` option names, when it is offered at all:
    /// the Shell command's first word, else the tool. Never offered in PLAN
    /// mode, nor for slash programs (`/bin/sh`) or wrappers like sudo (the
    /// word comes from the gate's [`shell_program`], so the label and the
    /// stored rule always agree).
    fn always_offer(&self) -> Option<String> {
        if self.parked {
            return None;
        }
        if self.info.mode.trim().eq_ignore_ascii_case("plan") {
            return None;
        }
        // Every Video create asks: there is no "always" for it.
        if self.info.tool == "Video" {
            return None;
        }
        // A SessionSpawn brief is never saved to auto_allow: later briefs would spawn unshown.
        // `auto_allow` in config still works. (The name is `SESSION_SPAWN_TOOL` in the CLI.)
        if self.info.tool == "SessionSpawn" {
            return None;
        }
        if self.info.tool == "Shell" {
            let command = self.info.detail.trim_start_matches("$ ").trim_start();
            let program = shell_program(command)?;
            (!program.contains('/') && !is_always_wrapper(&program)).then_some(program)
        } else {
            Some(self.info.tool.clone())
        }
    }

    /// The editable command: the Shell command without its `$ `, else the detail.
    fn editable(&self) -> String {
        if self.info.tool == "Shell" {
            self.info
                .detail
                .trim_start_matches("$ ")
                .trim_start()
                .to_string()
        } else {
            self.info.detail.clone()
        }
    }

    /// Whether the card is of a media tool, whose detail is one field per line.
    fn is_media(&self) -> bool {
        matches!(self.info.tool.as_str(), "Image" | "Video")
    }

    /// Whether `e` offers to edit the detail as a command. An Image or Video call's detail is its fields,
    /// not a command: editing it would only send a revised call back as a message, so no edit.
    fn can_edit(&self) -> bool {
        !self.parked && !self.is_media()
    }

    /// What the call reaches: `writes notes.txt, network, pipes 2
    /// programs` after the dim `access:` label. None when it does none.
    fn access_text(&self) -> Option<String> {
        let reach = &self.info.reach;
        let mut parts = Vec::new();
        if reach.write.on {
            parts.push(match &reach.write.qualifier {
                Some(path) => format!("writes {path}"),
                None => "writes files".to_string(),
            });
        }
        if reach.network.on {
            parts.push("network".to_string());
        }
        if reach.pipe.on {
            parts.push(match &reach.pipe.qualifier {
                Some(count) => format!("pipes {count}"),
                None => "pipes".to_string(),
            });
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// The option labels with their scope, in key order: yes, [always],
    /// no. The scope rides on the always label's row while it fits, else
    /// on its own continuation row (mock §S4).
    fn options(&self) -> Vec<(String, Option<String>)> {
        if self.parked {
            return vec![
                ("yes".to_string(), None),
                ("approve and detach".to_string(), None),
                ("no".to_string(), None),
            ];
        }
        let mut options = vec![("yes".to_string(), None)];
        if let Some(program) = self.always_offer() {
            // Shell and Image approvals live for this session only; other
            // tools persist to the mode's auto-allow.
            let scope = if matches!(self.info.tool.as_str(), "Shell" | "Image") {
                "this session".to_string()
            } else {
                format!("in {}", self.info.mode.trim().to_lowercase())
            };
            options.push((format!("yes, always for {program}"), Some(scope)));
        }
        options.push(("no, tell it why".to_string(), None));
        options
    }

    /// The pane for the current state. An Image card keeps its action, fields and choices in
    /// [`IMAGE_CARD_ROWS`]: its prompt gives up rows past that, and a row says how many it hides.
    fn pane(&self, width: usize) -> Pane {
        let mut pane = self.build_pane(width, None);
        if self.is_media() {
            let height = pane.render(width).len();
            if height > IMAGE_CARD_ROWS {
                let excess = height - IMAGE_CARD_ROWS;
                let prompt_rows = self.image_rows(width, None).1;
                let keep = prompt_rows.saturating_sub(excess + 1).max(1);
                pane = self.build_pane(width, Some(keep));
            }
        }
        pane
    }

    /// The pane's rows for the current state. `keep` is how many prompt rows an Image card shows.
    fn build_pane(&self, width: usize, keep: Option<usize>) -> Pane {
        let st = PaneStyle::current();
        let mut pane = Pane::new(self.title());
        pane.chip = Chip::Warn;
        if let Some(facts) = self.facts() {
            pane.facts = Line::from(vec![Span::styled(facts, st.dim_style())]);
        }
        if self.is_media() {
            pane.top = self.image_rows(width, keep).0;
        } else {
            // The subject: `$ command` for Shell, the detail otherwise. A narrow pane wraps
            // the command to a second row aligned under it (mock §S4).
            let is_shell = self.info.tool == "Shell";
            let wrap = width.saturating_sub(if is_shell { 6 } else { 4 });
            let detail = self.editable();
            for (n, part) in wrap_text(&detail, wrap).into_iter().enumerate() {
                let mut subject = if n == 0 {
                    vec![Span::raw("  ")]
                } else if is_shell {
                    vec![Span::raw("    ")]
                } else {
                    vec![Span::raw("  ")]
                };
                if is_shell && n == 0 {
                    subject.push(Span::styled("$ ", st.dim_style()));
                }
                subject.push(Span::styled(part, st.text_style()));
                pane.top.push(Line::from(subject));
            }
        }
        if let Some(access) = self.access_text() {
            pane.top.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("access:".to_string(), st.dim_style()),
                Span::styled(format!(" {access}"), st.text_style()),
            ]));
        }
        if self.editing {
            pane.input = Some(input_line(self.edit.get_value(), "", self.focused));
            let run = key_hint_text("tui.input.submit");
            let cancel = key_hint_text("tui.select.cancel");
            pane.hint = fit_hint_line(
                &[(run.as_str(), "run"), (cancel.as_str(), "cancel")],
                false,
                width,
            );
        } else {
            let options = self.options();
            let count = options.len();
            let item_budget = width.saturating_sub(4);
            for (i, (label, scope)) in options.into_iter().enumerate() {
                // The row's number is the key that picks it (K-P5).
                let number = format!("{}  ", key_hint_text(PICK_IDS[i.min(2)]));
                let inline = match &scope {
                    Some(scope) => format!("{label} {scope}"),
                    None => label.clone(),
                };
                let mut spans = vec![
                    Span::styled(number.clone(), st.text_style()),
                    Span::styled(label, st.text_style()),
                ];
                if visible_width(&number) + 2 + visible_width(&inline) <= item_budget {
                    if let Some(scope) = scope {
                        spans.push(Span::styled(format!(" {scope}"), st.text_style()));
                    }
                } else if let Some(scope) = scope {
                    pane.flow.entry(i).or_default().push(Line::from(vec![
                        Span::raw("        "),
                        Span::styled(scope, st.text_style()),
                    ]));
                }
                pane.rows.push(Line::from(spans));
            }
            pane.selected = Some(self.selected.min(count - 1));
            pane.input = Some(input_line(&self.reply, "or type a reply", self.focused));
            let pick = format!(
                "{}–{}",
                key_hint_text(PICK_IDS[0]),
                key_hint_text(PICK_IDS[count.min(PICK_IDS.len()) - 1])
            );
            let action = if self.parked {
                Some((key_hint_text("app.permission.detach"), "approve and detach"))
            } else if self.can_edit() {
                Some((key_hint_text("app.permission.edit"), "edit first"))
            } else {
                None
            };
            // The hint names the design's items only. `y` and `n` still
            // answer while the reply is empty (decision 2026-11-05); the
            // hint does not list them.
            let mut items = vec![(pick.as_str(), "pick")];
            if let Some((key, label)) = &action {
                items.push((key.as_str(), *label));
            }
            let mut hint = fit_hint_line(&items, false, width);
            let tail = "or type a reply";
            if hint.width() + " · ".len() + tail.len() <= width.saturating_sub(2) {
                hint.spans.push(Span::styled(" · ", st.dim_style()));
                hint.spans.push(Span::styled(tail, st.dim_style()));
            }
            pane.hint = hint;
        }
        pane.style = Some(st);
        pane
    }

    /// The Image card's rows above the choices: the action line, then one row per field. Each
    /// value is hard-wrapped by width under its label, so a long path or a prompt with no spaces
    /// shows in full. `keep` shows that many prompt rows and one more row that says how many are
    /// hidden. The prompt's note (`… (+N more characters)`) is never cut: it stays under the
    /// hidden row. A cut that would hide one row is skipped. The second value is the prompt's
    /// row count before any cut, without the note.
    fn image_rows(&self, width: usize, keep: Option<usize>) -> (Vec<Line<'static>>, usize) {
        let st = PaneStyle::current();
        let indent = " ".repeat(2 + FIELD_LABEL_COLUMNS);
        let mut rows: Vec<Line<'static>> = Vec::new();
        let mut prompt = 0..0;
        for (i, line) in self.info.detail.lines().enumerate() {
            if i == 0 {
                for part in hard_wrap(line, width.saturating_sub(4)) {
                    rows.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(part, st.text_style()),
                    ]));
                }
                continue;
            }
            let label: String = line.chars().take(FIELD_LABEL_COLUMNS).collect();
            let value: String = line.chars().skip(FIELD_LABEL_COLUMNS).collect();
            // Two cells of pad, the label and the value must fit in the row's `width - 2`.
            let value_width = width.saturating_sub(4 + FIELD_LABEL_COLUMNS);
            let start = rows.len();
            let is_prompt = label == IMAGE_PROMPT_LABEL;
            let (text, note) = if is_prompt {
                split_note(&value)
            } else {
                (value, String::new())
            };
            for (n, part) in hard_wrap(&text, value_width).into_iter().enumerate() {
                let lead = if n == 0 {
                    Span::styled(format!("  {label}"), st.dim_style())
                } else {
                    Span::raw(indent.clone())
                };
                rows.push(Line::from(vec![lead, Span::styled(part, st.text_style())]));
            }
            if is_prompt {
                prompt = start..rows.len();
                if !note.is_empty() {
                    for part in hard_wrap(&note, value_width) {
                        rows.push(Line::from(vec![
                            Span::raw(indent.clone()),
                            Span::styled(part, st.text_style()),
                        ]));
                    }
                }
            }
        }
        let total = prompt.len();
        if let Some(keep) = keep.filter(|keep| total.saturating_sub(*keep) >= 2) {
            let hidden = total - keep;
            rows.drain(prompt.start + keep..prompt.end);
            rows.insert(
                prompt.start + keep,
                Line::from(Span::styled(
                    format!("{indent}… {hidden} more rows hidden"),
                    st.dim_style(),
                )),
            );
        }
        (rows, total)
    }

    /// Answers with the option at `index` (0 is yes, the last is no).
    fn choose(&mut self, index: usize) {
        if self.parked {
            match index {
                0 => self.done(ClearanceChoice::Once),
                1 => {
                    if let Some(detach) = self.on_detach.take() {
                        detach();
                    }
                }
                _ => self.done(ClearanceChoice::Deny { reason: None }),
            }
            return;
        }
        let count = self.options().len();
        if index == 0 {
            self.done(ClearanceChoice::Once);
        } else if index + 1 >= count {
            self.done(ClearanceChoice::Deny { reason: None });
        } else {
            self.done(ClearanceChoice::Always);
        }
    }
}

/// The option keys, in order: `pick1` answers option 1, and so on.
const PICK_IDS: [&str; 3] = [
    "app.permission.pick1",
    "app.permission.pick2",
    "app.permission.pick3",
];

impl Component for ClearanceCard {
    fn render(&mut self, width: u16) -> Vec<String> {
        self.pane(width as usize).render(width as usize)
    }

    fn handle_input(&mut self, data: &str) {
        if self.editing {
            // An exact esc cancels the edit; sequences (arrows) edit the text.
            if data == "\x1b" {
                self.editing = false;
                self.edit.set_focused(false);
                return;
            }
            if data == "\r" || data == "\n" {
                let revised = self.edit.get_value().trim().to_string();
                if !revised.is_empty() {
                    self.done(ClearanceChoice::Revise(revised));
                }
                return;
            }
            self.edit.handle_input(data);
            return;
        }
        // Card keys fire only while no reply is typed: once text is there,
        // letters join it, Enter sends it as the denial's reason, and Esc
        // clears it first (a second Esc denies).
        if !self.reply.is_empty() {
            match data {
                "\r" | "\n" => {
                    let reply = std::mem::take(&mut self.reply);
                    self.done(ClearanceChoice::Deny {
                        reason: non_empty(reply),
                    });
                }
                "\x1b" => self.reply.clear(),
                "\u{7f}" | "\u{8}" => {
                    self.reply.pop();
                }
                _ => push_text(&mut self.reply, data),
            }
            return;
        }
        let count = self.options().len();
        let kb = get_keybindings();
        match data {
            // Esc alone is no (spec §6.2).
            "\x1b" => self.done(ClearanceChoice::Deny { reason: None }),
            "\r" | "\n" => self.choose(self.selected),
            _ if kb.matches(data, "app.permission.edit") && self.can_edit() => {
                self.editing = true;
                self.edit.set_value(self.editable());
                // Editing starts at the end of the command (ctrl+e).
                self.edit.handle_input("\x05");
                self.edit.set_focused(self.focused);
            }
            _ if kb.matches(data, "app.permission.pick1") => self.choose(0),
            _ if kb.matches(data, "app.permission.pick2") && count >= 2 => self.choose(1),
            _ if kb.matches(data, "app.permission.pick3") && count >= 3 => self.choose(2),
            _ if kb.matches(data, "app.permission.detach") && self.parked => self.choose(1),
            // The dialog letters (K-P4), only here with no reply typed: y and n
            // answer at once. a moves the highlight to the always row; enter confirms it.
            _ if kb.matches(data, "app.dialog.yes") => self.choose(0),
            _ if kb.matches(data, "app.dialog.always") && count >= 3 && !self.parked => {
                self.selected = 1
            }
            _ if kb.matches(data, "app.dialog.no") => self.choose(count - 1),
            "\u{7f}" | "\u{8}" => {}
            _ if matches_key(data, "up") => {
                self.selected = (self.selected + count - 1) % count;
            }
            _ if matches_key(data, "down") => self.selected = (self.selected + 1) % count,
            _ => push_text(&mut self.reply, data),
        }
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        if self.editing {
            self.edit.set_focused(focused);
        }
    }
}

/// `text` cut into rows of at most `width` columns, by display width. A character is never
/// cut, and a wide one that would pass a row's end starts the next row. Empty text is one row.
fn hard_wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut row_width = 0;
    for ch in text.chars() {
        let w = visible_width(ch.encode_utf8(&mut [0; 4]));
        if row_width > 0 && row_width + w > width {
            rows.push(std::mem::take(&mut row));
            row_width = 0;
        }
        row.push(ch);
        row_width += w;
    }
    rows.push(row);
    rows
}

/// Splits a prompt's value into its text and its note: the `… (+N more characters)` the gate
/// adds after a cut prompt. The note is empty when the value has none.
fn split_note(value: &str) -> (String, String) {
    match value.rsplit_once("… (+") {
        Some((text, tail)) if tail.ends_with(" more characters)") => {
            (text.to_string(), format!("… (+{tail}"))
        }
        _ => (value.to_string(), String::new()),
    }
}

/// Appends `data` to the typed reply when it is a single printable key
/// (multi-key sequences like arrows never type).
fn push_text(reply: &mut String, data: &str) {
    let mut chars = data.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if !c.is_control() {
            reply.push(c);
        }
    }
}

fn non_empty(text: String) -> Option<String> {
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}
