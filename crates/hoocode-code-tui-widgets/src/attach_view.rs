//! The view inside a task: an agent's own transcript, or a shell job's output,
//! in place of the chat.
//!
//! Two rows stand above it, the path (`main › Review cart and tax › Review
//! src/cart.js`) and the task's state, and for a shell job the command. Where
//! the prompt was stands a row with the keys ([`AttachPrompt`]), which holds
//! the keyboard: esc goes up one level, tab to the next task beside this one,
//! `x` twice stops it, and `ctrl+x` with a number goes further in.

use hoocode_code_tui_keybindings::key_hint_text;
use hoocode_tui_keys::{get_keybindings, is_key_release};
use hoocode_tui_ratatui::{Line, Modifier, Span};
use hoocode_tui_render::Component;
use hoocode_tui_util::{truncate_at_word, visible_width};

use crate::pane::{fit_hint_line, wrap_text, Pane, PaneStyle};
use crate::task_list::{state_spans, ItemState};

/// The rows above the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachHeader {
    /// The titles from the top task down to this one.
    path: Vec<String>,
    state: ItemState,
    /// What the state row says after its dot (`1 of 2 done · 36s`).
    facts: String,
    /// A shell job's whole command.
    command: Option<String>,
}

impl AttachHeader {
    pub fn new(path: Vec<String>) -> Self {
        Self {
            path,
            state: ItemState::Waiting,
            facts: "loading".to_string(),
            command: None,
        }
    }

    pub fn set_path(&mut self, path: Vec<String>) {
        self.path = path;
    }

    pub fn set_state(&mut self, state: ItemState, facts: &str) {
        self.state = state;
        self.facts = facts.to_string();
    }

    pub fn set_command(&mut self, command: &str) {
        self.command = Some(command.to_string());
    }

    /// The path in `width` columns. This task's title stays whole as long as
    /// it can; the tasks between it and the top one give way first.
    fn path_line(&self, width: usize) -> Line<'static> {
        let st = PaneStyle::current();
        let Some((last, above)) = self.path.split_last() else {
            return Line::from(Span::styled("main", st.dim_style()));
        };
        let whole = |above: &[String]| -> String {
            std::iter::once("main")
                .chain(above.iter().map(String::as_str))
                .map(|name| format!("{name} › "))
                .collect()
        };
        let mut lead = whole(above);
        let mut hidden = 0;
        while visible_width(&lead) + visible_width(last) > width && hidden < above.len() {
            hidden += 1;
            let mut short = vec!["…".to_string()];
            short.extend_from_slice(&above[hidden..]);
            lead = whole(&short);
        }
        let room = width.saturating_sub(visible_width(&lead));
        Line::from(vec![
            Span::styled(lead, st.dim_style()),
            Span::styled(
                truncate_at_word(last, room.max(8)),
                st.text_style().add_modifier(Modifier::BOLD),
            ),
        ])
    }
}

impl Component for AttachHeader {
    fn render(&mut self, width: u16) -> Vec<String> {
        let width = usize::from(width);
        let inner = width.saturating_sub(2);
        let st = PaneStyle::current();
        let mut pane = Pane::new("");
        pane.top.push(self.path_line(inner));
        let mut state = state_spans(self.state);
        state.push(Span::styled(
            truncate_at_word(&self.facts, inner.saturating_sub(2)),
            st.dim_style(),
        ));
        pane.top.push(Line::from(state));
        if let Some(command) = &self.command {
            let lines = command
                .lines()
                .flat_map(|line| wrap_text(line, inner.saturating_sub(4)));
            for (n, line) in lines.enumerate() {
                let lead = if n == 0 { "  $ " } else { "    " };
                pane.top.push(Line::from(vec![
                    Span::styled(lead, st.dim_style()),
                    Span::styled(line, st.text_style()),
                ]));
            }
        }
        pane.style = Some(st);
        pane.render(width)
    }
}

/// What a key inside a task asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsideKey {
    /// One level up.
    Up,
    /// All the way back to the main chat.
    Main,
    /// The next task beside this one.
    Next,
    Stop,
    /// Copy a shell job's output.
    Copy,
}

/// The prompt's place while the view is inside a task: its keys.
#[derive(Debug, Default)]
pub struct AttachPrompt {
    asked: Vec<InsideKey>,
    /// A shell job's output, which can be copied.
    output: bool,
    /// What can be done now, set by the app each pass.
    can_stop: bool,
    has_next: bool,
    /// How many numbered tasks there are to go into.
    inside: usize,
    /// One `x` was pressed.
    confirming: bool,
}

impl AttachPrompt {
    pub fn new() -> Self {
        Self::default()
    }

    /// The keys of a shell job's output.
    pub fn for_output() -> Self {
        Self {
            output: true,
            ..Self::default()
        }
    }

    /// What the task allows now.
    pub fn set_choices(&mut self, can_stop: bool, has_next: bool, inside: usize) {
        self.can_stop = can_stop;
        self.has_next = has_next;
        self.inside = inside;
        self.confirming &= can_stop;
    }

    /// The keys pressed since the last call, in order.
    pub fn take_asked(&mut self) -> Vec<InsideKey> {
        std::mem::take(&mut self.asked)
    }

    fn hints(&self) -> Vec<(String, &'static str)> {
        if self.confirming {
            return vec![(key_hint_text("app.inside.stop"), "again to stop it")];
        }
        let mut hints = vec![(key_hint_text("app.inside.up"), "up")];
        if self.has_next {
            hints.push((key_hint_text("app.inside.next"), "next one"));
        }
        if self.inside > 0 {
            let first = key_hint_text("app.tasks.go1");
            let keys = match (self.inside, first.strip_suffix('1')) {
                (1, _) | (_, None) => first.clone(),
                (n, Some(leader)) => format!("{leader}1-{}", n.min(9)),
            };
            hints.push((keys, "go in"));
        }
        if self.output {
            hints.push((key_hint_text("app.inside.copy"), "copy output"));
        }
        if self.can_stop {
            let what = if self.output {
                "stop it"
            } else {
                "stop this one"
            };
            hints.push((key_hint_text("app.inside.stop"), what));
        }
        hints
    }
}

impl Component for AttachPrompt {
    fn render(&mut self, width: u16) -> Vec<String> {
        let width = usize::from(width);
        let hints = self.hints();
        let refs: Vec<(&str, &str)> = hints.iter().map(|(k, a)| (k.as_str(), *a)).collect();
        let mut pane = Pane::new("");
        pane.hint = fit_hint_line(&refs, false, width);
        pane.style = Some(PaneStyle::current());
        pane.render(width)
    }

    /// The session's clear and exit keys (ctrl+c, ctrl+d) go back to the main
    /// chat: this view has the keyboard, so they would do nothing here.
    fn handle_input(&mut self, data: &str) {
        if is_key_release(data) {
            return;
        }
        let kb = get_keybindings();
        let confirmed = std::mem::take(&mut self.confirming);
        let pressed = [
            ("app.inside.up", InsideKey::Up),
            ("app.inside.next", InsideKey::Next),
            ("app.inside.copy", InsideKey::Copy),
            ("app.inside.stop", InsideKey::Stop),
            ("app.clear", InsideKey::Main),
            ("app.exit", InsideKey::Main),
        ]
        .into_iter()
        .find(|(id, _)| kb.matches(data, id))
        .map(|(_, key)| key);
        match pressed {
            // Esc takes the question back first.
            Some(InsideKey::Up) if confirmed => {}
            Some(InsideKey::Stop) if !self.can_stop => {}
            Some(InsideKey::Stop) if !confirmed => self.confirming = true,
            Some(InsideKey::Copy) if !self.output => {}
            Some(key) => self.asked.push(key),
            None => {}
        }
    }

    fn is_focusable(&self) -> bool {
        true
    }
}
