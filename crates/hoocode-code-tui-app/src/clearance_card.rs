//! The permission card, a blocking pane in the prompt's slot: a yellow
//! `Allow Shell?` chip with the task that asks beside it, the whole call, what
//! it writes, then numbered options and the reply row.
//!
//! A command is shown in full, one row for each command of the line
//! ([`command_parts`]), so nothing runs that was not on screen. A command too
//! long for the card scrolls inside it (`pgup`/`pgdn`), and a row says how much is
//! out of view. `always` is offered for a single command that the rule would
//! really cover, never for a line of several.
//!
//! `1`/`2`/`3` pick, `e` edits first, `o` shows the agent that asks behind the
//! card, and every other letter types a reply that `enter` sends as the
//! denial's reason. While the reply is empty `y` answers yes and `n` no at once
//! (the hint does not list them); `a` only moves the highlight to the always
//! row, and `enter` confirms it. With no always row `a` types like any letter.
//!
//! An edit cannot run inside the gate (the call's arguments are fixed), so
//! `enter` denies the call and the agent gets the edited text to run instead.

use hoocode_code_permissions::{
    always_allows, command_parts, shell_program, ClearanceChoice, ClearanceInfo, IMAGE_PROMPT_LABEL,
};
use hoocode_code_tui_keybindings::key_hint_text;
use hoocode_code_tui_widgets::pane::{fit_hint_line, input_line, wrap_text, Chip, Pane, PaneStyle};
use hoocode_tui_components::Input;
use hoocode_tui_keys::{get_keybindings, matches_key};
use hoocode_tui_ratatui::{Line, Modifier, Span};
use hoocode_tui_render::Component;
use hoocode_tui_util::visible_width;

/// What the card answers with (the gate's [`ClearanceChoice`], sent on).
pub type ClearanceAnswer = Box<dyn FnOnce(ClearanceChoice)>;

/// The most rows an Image or Video card takes. Past it the prompt gives up rows, so a 20-row terminal
/// keeps the action, the fields and the choices, with three rows of transcript and the status line.
const IMAGE_CARD_ROWS: usize = 16;

/// Most rows of a command shown at once; the rest scrolls.
const COMMAND_ROWS: usize = 12;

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
    /// The tasks from the top one to the one that asks, when an agent asks.
    path: Vec<String>,
    /// The first row of a long command that shows.
    scroll: usize,
    /// How far a long command can scroll, set by the last draw.
    scroll_end: std::cell::Cell<usize>,
    /// Runs when the person wants to see the agent that asks (`o`).
    on_open: Option<Box<dyn Fn()>>,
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
            path: Vec::new(),
            scroll: 0,
            scroll_end: std::cell::Cell::new(0),
            on_open: None,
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

    /// Names the task that asks by its path, and lets `o` show that agent.
    pub fn asked_by(mut self, path: Vec<String>, on_open: Box<dyn Fn()>) -> Self {
        self.set_asker(path, on_open);
        self
    }

    /// [`Self::asked_by`] for a card that is already up.
    pub fn set_asker(&mut self, path: Vec<String>, on_open: Box<dyn Fn()>) {
        self.path = path;
        self.on_open = Some(on_open);
    }

    /// The run that asks, while the card can name only its kind of agent.
    pub fn unnamed_run(&self) -> Option<&str> {
        let run = self.info.run.as_deref()?;
        (!self.parked && self.path.is_empty()).then_some(run)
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

    /// The facts after the chip, and the rows they continue on: what a clip
    /// costs, or the path to the task that asks.
    fn facts(&self, width: usize) -> (Line<'static>, Vec<Line<'static>>) {
        let st = PaneStyle::current();
        let one = |text: String| (Line::from(Span::styled(text, st.dim_style())), Vec::new());
        if self.parked {
            return one("parked call from a detached run".to_string());
        }
        if let Some(cost) = self.cost() {
            return one(cost);
        }
        let Some((last, above)) = self.path.split_last() else {
            return match &self.info.from {
                Some(from) => one(format!("from {from}")),
                None => one(String::new()),
            };
        };
        // The chip, its spaces and the gap before the facts.
        let start = visible_width(&self.title()) + 4;
        let mut rows: Vec<Line<'static>> = Vec::new();
        let mut spans = vec![Span::styled("from ", st.dim_style())];
        let mut used = start + 5;
        let names = above
            .iter()
            .map(|name| (name, false))
            .chain(std::iter::once((last, true)));
        for (i, (name, asks)) in names.enumerate() {
            let lead = if i == 0 { "" } else { " › " };
            let room = width.saturating_sub(start + 4).max(12);
            let name = hoocode_tui_util::truncate_to_width(name, room, "…", false);
            let next = visible_width(lead) + visible_width(&name);
            if i > 0 && used + next + 1 > width {
                rows.push(Line::from(std::mem::take(&mut spans)));
                used = start + 2;
                spans.push(Span::raw(" ".repeat(start.saturating_sub(1))));
                spans.push(Span::styled("› ", st.dim_style()));
            } else {
                spans.push(Span::styled(lead, st.dim_style()));
            }
            used += next;
            let style = if asks {
                st.text_style().add_modifier(Modifier::BOLD)
            } else {
                st.text_style()
            };
            spans.push(Span::styled(name, style));
        }
        rows.push(Line::from(spans));
        let first = rows.remove(0);
        (first, rows)
    }

    /// What a clip costs, as the title says it (`about 120 credits`).
    fn cost(&self) -> Option<String> {
        if !self.is_media() {
            return None;
        }
        let cost = self
            .info
            .detail
            .lines()
            .find_map(|line| line.strip_prefix("Cost    "))?;
        Some(match cost.split_once(" (") {
            Some(("unknown", _)) => "cost unknown".to_string(),
            Some((cost, _)) => cost.to_string(),
            None => cost.to_string(),
        })
    }

    /// The program the `always` option names, when it is offered at all: the
    /// one program of a Shell command that the rule would cover (the gate's own
    /// [`always_allows`] decides), else the tool. Never in PLAN mode.
    fn always_offer(&self) -> Option<String> {
        if self.parked || self.info.mode.trim().eq_ignore_ascii_case("plan") {
            return None;
        }
        match self.info.tool.as_str() {
            // Every clip asks, and a brief is never saved: later ones would
            // run unseen. `auto_allow` in the config still works.
            "Video" | "SessionSpawn" => None,
            "Shell" => {
                let command = self.editable();
                let program = shell_program(&command)?;
                let covered = command_parts(&command).len() == 1
                    && always_allows(&command, std::slice::from_ref(&program));
                covered.then_some(program)
            }
            tool => Some(tool.to_string()),
        }
    }

    /// What `e` edits: a command without its `$ `, a picture's or a clip's
    /// prompt, else the detail.
    fn editable(&self) -> String {
        if self.is_media() {
            let prompt = self
                .info
                .detail
                .lines()
                .find_map(|line| line.strip_prefix(IMAGE_PROMPT_LABEL))
                .unwrap_or_default();
            return split_note(prompt).0;
        }
        match self.info.detail.strip_prefix("$ ") {
            Some(command) if self.info.tool == "Shell" => command.trim_start().to_string(),
            _ => self.info.detail.clone(),
        }
    }

    /// Whether the card is of a media tool, whose detail is one field per line.
    fn is_media(&self) -> bool {
        matches!(self.info.tool.as_str(), "Image" | "Video")
    }

    /// Whether `e` edits: not a parked call, whose arguments are fixed, and not
    /// a clip that is only resumed.
    fn can_edit(&self) -> bool {
        !self.parked && !self.editable().is_empty()
    }

    /// What the call changes or reaches: `writes notes.txt, uses the network`.
    fn access_text(&self) -> Option<String> {
        // A picture or a clip is made by the provider its model row names.
        if self.is_media() {
            return None;
        }
        let reach = &self.info.reach;
        let mut parts = Vec::new();
        if reach.write.on {
            parts.push(match &reach.write.qualifier {
                Some(path) => format!("writes {path}"),
                None => "writes files".to_string(),
            });
        }
        if reach.network.on {
            parts.push("uses the network".to_string());
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// The rows of what the call does. A Shell command's: what joins each command to the
    /// one before, then the command, wrapped under itself. Any other call's: its detail.
    fn command_rows(&self, width: usize) -> Vec<Line<'static>> {
        let st = PaneStyle::current();
        if self.info.tool != "Shell" {
            return self
                .editable()
                .lines()
                .flat_map(|line| wrap_text(line, width.saturating_sub(4)))
                .map(|part| Line::from(vec![Span::raw("  "), Span::styled(part, st.text_style())]))
                .collect();
        }
        let wrap = width.saturating_sub(7);
        let mut rows = Vec::new();
        for (i, part) in command_parts(&self.editable()).into_iter().enumerate() {
            let joiner = if i == 0 { "$" } else { part.joiner };
            let lines = part.text.lines().flat_map(|line| wrap_text(line, wrap));
            for (n, line) in lines.enumerate() {
                let lead = if n == 0 { joiner } else { "" };
                let indent = if n == 0 { "" } else { "  " };
                rows.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(format!("{lead:<3}"), st.dim_style()),
                    Span::styled(format!("{indent}{line}"), st.text_style()),
                ]));
            }
        }
        rows
    }

    /// The command's rows that show: all of them, or a window with a row that
    /// says how many are out of view and which keys bring them in.
    fn command_window(&self, width: usize) -> Vec<Line<'static>> {
        let st = PaneStyle::current();
        let rows = self.command_rows(width);
        if rows.len() <= COMMAND_ROWS + 1 {
            self.scroll_end.set(0);
            return rows;
        }
        let end = rows.len() - COMMAND_ROWS;
        self.scroll_end.set(end);
        let from = self.scroll.min(end);
        let (above, below) = (from, end - from);
        let mut shown: Vec<Line<'static>> = rows[from..from + COMMAND_ROWS].to_vec();
        let out = match (above, below) {
            (0, below) => format!("{below} more rows"),
            (above, 0) => format!("{above} rows above"),
            (above, below) => format!("{above} rows above, {below} more"),
        };
        shown.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{out}  "), st.dim_style()),
            Span::styled(
                hoocode_code_tui_keybindings::key_pair_hint(
                    "app.scroll.pageUp",
                    "app.scroll.pageDown",
                ),
                st.text_style(),
            ),
            Span::styled(" read on", st.dim_style()),
        ]));
        shown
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
        let (facts, more_facts) = self.facts(width);
        pane.facts = facts;
        pane.top = more_facts;
        if self.is_media() {
            pane.top.extend(self.image_rows(width, keep).0);
        } else {
            pane.top.extend(self.command_window(width));
        }
        if let Some(access) = self.access_text() {
            pane.top.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(access, st.dim_style()),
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
            let open = key_hint_text("app.permission.open");
            if self.on_open.is_some() {
                items.push((open.as_str(), "open this agent"));
            }
            let no = key_hint_text("tui.select.cancel");
            items.push((no.as_str(), "no"));
            pane.hint = fit_hint_line(&items, false, width);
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
            // `Video create` says nothing the title does not, and the cost is there too.
            if (i == 0 && line.ends_with(" create")) || line.starts_with("Cost    ") {
                continue;
            }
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
            // `magic-hour/ltx-2.5` reads `ltx-2.5 from magic-hour`.
            let value = match value.split_once('/') {
                Some((provider, model)) if label == "Model   " => {
                    format!("{model} from {provider}")
                }
                _ => value,
            };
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
                    let choice = match (self.is_media(), &self.info.from) {
                        // The call comes back with the new prompt, and asks again.
                        (true, _) => ClearanceChoice::Deny {
                            reason: Some(format!("Make it with this prompt instead: {revised}")),
                        },
                        // The agent that asked gets the command, not the main chat.
                        (false, Some(_)) => ClearanceChoice::Deny {
                            reason: Some(format!("Not that one. Use this instead: {revised}")),
                        },
                        (false, None) => ClearanceChoice::Revise(revised),
                    };
                    self.done(choice);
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
            _ if kb.matches(data, "app.scroll.pageDown") => {
                let end = self.scroll_end.get();
                self.scroll = (self.scroll + COMMAND_ROWS - 1).min(end);
            }
            _ if kb.matches(data, "app.scroll.pageUp") => {
                self.scroll = self.scroll.saturating_sub(COMMAND_ROWS - 1);
            }
            _ if kb.matches(data, "app.permission.open") && self.on_open.is_some() => {
                if let Some(open) = &self.on_open {
                    open();
                }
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
