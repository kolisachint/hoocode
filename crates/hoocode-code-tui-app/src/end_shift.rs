//! The quit dialogs (declutter spec, Dialogs): the `Quit?` pane in the
//! prompt's slot. With nothing running it carries the session's totals
//! (`enter` quits, `esc` stays). While agents, pictures or shell jobs run it
//! lists them with what the quit does to each: `k` stops all of it, `l` keeps
//! the shell jobs, `esc` stays.

use hoocode_code_task_store::task_store;
use hoocode_code_tui_keybindings::{key_hint_text, matches_app_key};
use hoocode_code_tui_widgets::pane::{fit_hint_line, Chip, Pane, PaneStyle};
use hoocode_code_tui_widgets::task_list::{row_line, Place, TaskList};
use hoocode_tui_ratatui::{Line, Span};
use hoocode_tui_render::Component;

/// The plain end-of-shift card's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndShiftChoice {
    End,
    Stay,
}

/// What the end-of-shift card answers with.
pub type EndShiftAnswer = Box<dyn FnOnce(EndShiftChoice)>;

/// The shift's debrief, from the session's real totals.
#[derive(Debug, Clone, PartialEq)]
pub struct ShiftDebrief {
    /// User messages (missions flown).
    pub missions: usize,
    /// Tool calls (steps taken).
    pub steps: usize,
    /// Cumulative input/output tokens.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Money spent.
    pub cost: f64,
}

/// The end-of-shift card: the debrief, then `enter` ends, `esc` stays.
pub struct EndShiftCard {
    debrief: ShiftDebrief,
    on_done: Option<EndShiftAnswer>,
}

impl EndShiftCard {
    /// The card for `debrief`; `on_done` answers exactly once.
    pub fn new(debrief: ShiftDebrief, on_done: EndShiftAnswer) -> Self {
        Self {
            debrief,
            on_done: Some(on_done),
        }
    }

    fn done(&mut self, choice: EndShiftChoice) {
        if let Some(answer) = self.on_done.take() {
            answer(choice);
        }
    }

    /// The session's totals, dim, after the title.
    fn facts(&self) -> String {
        format!(
            "{} messages · {} tool calls · ↑{} ↓{} · ${:.3}",
            self.debrief.missions,
            self.debrief.steps,
            format_tokens(self.debrief.input_tokens),
            format_tokens(self.debrief.output_tokens),
            self.debrief.cost
        )
    }
}

impl Component for EndShiftCard {
    fn render(&mut self, width: u16) -> Vec<String> {
        let st = PaneStyle::current();
        let mut pane = Pane::new("Quit?");
        pane.facts = Line::from(vec![Span::styled(self.facts(), st.dim_style())]);
        let confirm = key_hint_text("tui.select.confirm");
        let cancel = key_hint_text("tui.select.cancel");
        pane.hint = fit_hint_line(
            &[(confirm.as_str(), "quit"), (cancel.as_str(), "stay")],
            false,
            width as usize,
        );
        pane.style = Some(st);
        pane.render(width as usize)
    }

    fn handle_input(&mut self, data: &str) {
        match data {
            "\r" | "\n" => self.done(EndShiftChoice::End),
            "\x1b" => self.done(EndShiftChoice::Stay),
            _ => {}
        }
    }

    fn is_focusable(&self) -> bool {
        true
    }
}

/// What a quit does with the work that still runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndShiftJobsChoice {
    KillAll,
    /// Agents stop; shell jobs go on without the app.
    LeaveRunning,
    Stay,
}

/// What the card answers with.
pub type EndShiftJobsAnswer = Box<dyn FnOnce(EndShiftJobsChoice)>;

/// The question before a quit while work runs: everything that runs, and what
/// the quit does to it. It reads the task store on each draw, so a task that
/// ends while the question is up leaves the list. Enter does nothing: a habit
/// must not throw work away.
pub struct EndShiftJobsCard {
    on_done: Option<EndShiftJobsAnswer>,
}

impl EndShiftJobsCard {
    /// `on_done` answers exactly once.
    pub fn new(on_done: EndShiftJobsAnswer) -> Self {
        Self {
            on_done: Some(on_done),
        }
    }

    fn done(&mut self, choice: EndShiftJobsChoice) {
        if let Some(answer) = self.on_done.take() {
            answer(choice);
        }
    }
}

/// Most rows of work on the card.
const QUIT_ROWS: usize = 8;

impl Component for EndShiftJobsCard {
    fn render(&mut self, width: u16) -> Vec<String> {
        let width = usize::from(width);
        let st = PaneStyle::current();
        let list = TaskList::read(task_store());
        let counts = list.counts(Place::Main);
        let mut pane = Pane::new("Quit?");
        pane.chip = Chip::Warn;
        let verb = if counts.running() == 1 { "is" } else { "are" };
        let facts = match counts.running() {
            0 => "nothing runs any more".to_string(),
            _ => format!("{} {verb} running", counts.running_words()),
        };
        pane.facts = Line::from(vec![Span::styled(facts, st.dim_style())]);
        let items = list.quit_items();
        pane.rows = items
            .iter()
            .take(QUIT_ROWS)
            .map(|item| row_line(item, width.saturating_sub(4), width, false))
            .collect();
        if items.len() > QUIT_ROWS {
            pane.bottom.push(Line::from(Span::styled(
                format!("  {} more", items.len() - QUIT_ROWS),
                st.dim_style(),
            )));
        }
        let cancel = key_hint_text("tui.select.cancel");
        let stop = key_hint_text("app.quit.stop-jobs");
        let leave = key_hint_text("app.quit.leave-running");
        let mut hints = vec![(stop.as_str(), "stop all, quit")];
        if counts.jobs > 0 {
            hints.push((leave.as_str(), "quit, keep shell jobs"));
        }
        hints.push((cancel.as_str(), "stay"));
        pane.hint = fit_hint_line(&hints, false, width);
        pane.style = Some(st);
        pane.render(width)
    }

    fn handle_input(&mut self, data: &str) {
        match data {
            _ if matches_app_key(data, "app.quit.stop-jobs") => {
                self.done(EndShiftJobsChoice::KillAll)
            }
            _ if matches_app_key(data, "app.quit.leave-running") => {
                self.done(EndShiftJobsChoice::LeaveRunning)
            }
            "\x1b" => self.done(EndShiftJobsChoice::Stay),
            _ => {}
        }
    }

    fn is_focusable(&self) -> bool {
        true
    }
}

/// Compact token counts (`48.2k`), like the comms foot's totals.
fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}
