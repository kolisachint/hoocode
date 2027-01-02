//! The status line (declutter spec v2.1 to v2.9): ONE row under the prompt.
//!
//! Left slot: `◉ working · 4s · esc stop` while the model replies, `◉ waiting
//! for 21 agents · 44s` while the reply only waits, `◉ this agent is working ·
//! 31s` inside a task, a notice, `scrolled 43–61 of 78 · ↓ 3 new`, `search
//! query  1 match`, else how the last turn ended, until the next prompt.
//! Right slot, always, dim: session, model, context, cost, and `no asking`
//! while permissions are off.
//!
//! The component is a pure function of [`StatusLineData`]: no session reads,
//! no clock. The caller owns the state (and the notice's age): the mode
//! refreshes a shared [`StatusLineData`] each loop pass and
//! [`StatusLineView`] draws it as the screen's last row.
//!
//! Colours come from the existing palette tokens (`ink`, `dim`, `ok`, `err`,
//! `warn`). With colour off (NO_COLOR) only shapes, bold and dim are used.

use hoocode_code_tui_keybindings::key_hint_text;
use hoocode_code_tui_widgets::task_list::{state_spans, ItemState};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use hoocode_tui_ratatui::core::buffer::Buffer;
use hoocode_tui_ratatui::core::layout::Rect;
use hoocode_tui_ratatui::core::style::{Modifier, Style};
use hoocode_tui_ratatui::core::text::{Line, Span};
use hoocode_tui_ratatui::{bold, spans_width, truncate_spans, Palette, RatatuiComponent};
use hoocode_tui_render::Component;

/// Info notices leave the status line after this long.
pub const INFO_TTL: Duration = Duration::from_secs(3);
/// Warning notices leave the status line after this long.
pub const WARNING_TTL: Duration = Duration::from_secs(8);

/// Columns between the left and the right slot.
const GAP: usize = 2;
/// Blank columns at the left and at the right edge.
const PAD: usize = 1;

/// How a notice looks and how long it stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    /// Plain text; 3 s.
    Info,
    /// Yellow text; 8 s.
    Warning,
    /// Red `⊗`, dim text, the action key in normal text; never times out
    /// (`⊗ not signed in  /login`).
    Action,
}

/// A key and what it does, shown after a message: key normal, action dim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHint {
    pub key: String,
    pub action: String,
}

impl KeyHint {
    pub fn new(key: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            action: action.into(),
        }
    }
}

/// A one-row notice that takes the left slot for its timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusNotice {
    pub level: NoticeLevel,
    pub message: String,
    /// Keys after the message (`shift+alt+m back`); empty for none.
    pub keys: Vec<KeyHint>,
    /// How long the notice has been up; the caller advances it.
    pub age: Duration,
}

impl StatusNotice {
    pub fn new(level: NoticeLevel, message: impl Into<String>) -> Self {
        Self {
            level,
            message: message.into(),
            keys: Vec::new(),
            age: Duration::ZERO,
        }
    }

    /// The notice that needs an action and never times out.
    pub fn action(message: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            level: NoticeLevel::Action,
            message: message.into(),
            keys: vec![KeyHint::new(key, "")],
            age: Duration::ZERO,
        }
    }

    /// The timeout; `None` never times out.
    pub fn ttl(&self) -> Option<Duration> {
        match self.level {
            NoticeLevel::Info => Some(INFO_TTL),
            NoticeLevel::Warning => Some(WARNING_TTL),
            NoticeLevel::Action => None,
        }
    }

    /// Whether the timeout has passed (an action notice never expires).
    pub fn expired(&self) -> bool {
        self.ttl().is_some_and(|ttl| self.age >= ttl)
    }
}

/// How the last turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Done,
    Failed,
    Stopped,
}

/// The last turn's result, shown until the next prompt is sent.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnResult {
    pub outcome: TurnOutcome,
    pub elapsed: Duration,
    /// Zero is hidden.
    pub tokens: u64,
    /// Failed tool calls in a turn that still finished; zero is hidden.
    pub failed_calls: usize,
}

/// The scrolled-back bar: `scrolled 43–61 of 78 · ↓ 3 new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollInfo {
    pub top: usize,
    pub bottom: usize,
    pub total: usize,
    /// Rows that arrived below the view; zero is hidden.
    pub new_below: usize,
    pub keys: Vec<KeyHint>,
}

/// The search bar: `search  query  1 match`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchInfo {
    pub query: String,
    /// Number of matches.
    pub count: usize,
    /// The current match, 1-based; 0 when none is selected yet.
    pub index: usize,
    pub keys: Vec<KeyHint>,
}

/// The task the view is inside, in one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsideTask {
    pub state: ItemState,
    /// `this agent waits for 1 · 36s`.
    pub words: String,
}

/// Everything the status line shows. Owned, plain data.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatusLineData {
    /// Elapsed time of the running turn; `Some` while a turn runs.
    pub working: Option<Duration>,
    /// What a running turn waits for (`21 agents`) once the model has said its
    /// part: there is no reply to stop then.
    pub waiting: Option<String>,
    /// The view is inside this task.
    pub inside: Option<InsideTask>,
    /// What goes on with no reply that waits for it, and how to stop it.
    pub keeps_running: Option<String>,
    /// Shell jobs that still run after the turn; zero is hidden.
    pub jobs_running: usize,
    pub notice: Option<StatusNotice>,
    pub scroll: Option<ScrollInfo>,
    pub search: Option<SearchInfo>,
    pub last_turn: Option<TurnResult>,
    /// No working provider: left slot `⊗ not signed in  /login`, right side
    /// shows only the session.
    pub signed_out: bool,
    /// Anthropic subscription auth may bill paid extra usage: dim
    /// `extra usage  /settings`, until the setting turns it off. Persistent:
    /// it stays until the trigger goes away, never times out.
    pub extra_usage: bool,
    /// `--skip-permissions`: dim `no asking` on the right.
    pub skip_permissions: bool,
    pub plan_mode: bool,
    pub session: Option<String>,
    pub model: Option<String>,
    /// Thinking level after the model; hidden when `None` or empty.
    pub effort: Option<String>,
    /// Context fill in percent; `None` or under 1 is hidden.
    pub context_percent: Option<f64>,
    /// Session cost in dollars; under one cent is hidden.
    pub cost: Option<f64>,
    /// The process that holds the session the view follows (SA-12 row 5); 0 when unnamed.
    pub following: Option<u32>,
}

/// What the left slot shows after the priority rules.
#[derive(Debug, Clone, PartialEq)]
pub enum LeftSlot {
    Empty,
    Working(Duration),
    /// What the turn waits for, and for how long it has run.
    Waiting(String, Duration),
    Inside(InsideTask),
    KeepsRunning(String),
    Search(SearchInfo),
    Scroll(ScrollInfo),
    Notice(StatusNotice),
    /// The follow view: the process that holds the session (0 when unnamed).
    Following(u32),
    ExtraUsage,
    NotSignedIn,
    /// The last turn's result, and how many shell jobs still run.
    Turn(TurnResult, usize),
}

impl StatusLineData {
    /// The left slot by priority: the running turn, search or scroll
    /// position, a live one-row notice, the task the view is inside, what goes
    /// on after a stop, not signed in, the last turn's result, and extra usage
    /// while there is no result to show.
    pub fn left_slot(&self) -> LeftSlot {
        if let Some(elapsed) = self.working.filter(|_| self.inside.is_none()) {
            return match &self.waiting {
                Some(what) => LeftSlot::Waiting(what.clone(), elapsed),
                None => LeftSlot::Working(elapsed),
            };
        }
        if let Some(search) = &self.search {
            return LeftSlot::Search(search.clone());
        }
        if let Some(scroll) = &self.scroll {
            return LeftSlot::Scroll(scroll.clone());
        }
        if let Some(notice) = self.notice.as_ref().filter(|n| !n.expired()) {
            return LeftSlot::Notice(notice.clone());
        }
        if let Some(inside) = &self.inside {
            return LeftSlot::Inside(inside.clone());
        }
        if let Some(pid) = self.following {
            return LeftSlot::Following(pid);
        }
        if let Some(words) = &self.keeps_running {
            return LeftSlot::KeepsRunning(words.clone());
        }
        if self.signed_out {
            return LeftSlot::NotSignedIn;
        }
        match &self.last_turn {
            Some(turn) => LeftSlot::Turn(turn.clone(), self.jobs_running),
            None if self.extra_usage => LeftSlot::ExtraUsage,
            None => LeftSlot::Empty,
        }
    }
}

/// `4s`, `1m 05s`: whole seconds for the running turn.
pub fn format_clock(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// `5.0s` under ten seconds, then whole seconds (`11s`, `1m 05s`).
pub fn format_took(elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else {
        format_clock(Duration::from_secs(secs.round() as u64))
    }
}

/// `850 tokens`, `7.1k tokens`, `23k tokens`.
pub fn format_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        format!("{tokens} tokens")
    } else if tokens < 10_000 {
        format!("{:.1}k tokens", tokens as f64 / 1_000.0)
    } else {
        format!("{}k tokens", (tokens as f64 / 1_000.0).round() as u64)
    }
}

/// `$1.23`; `None` for under one cent.
pub fn format_cost(cost: f64) -> Option<String> {
    let cents = (cost * 100.0).round();
    (cents >= 1.0).then(|| format!("${:.2}", cents / 100.0))
}

/// The styles of one pass.
struct Styles {
    ink: Style,
    dim: Style,
    acc: Style,
    ok: Style,
    err: Style,
    plan: Style,
}

impl Styles {
    fn new(pal: &Palette) -> Self {
        if hoocode_code_tui_theme::chalk::enabled() {
            Self {
                ink: pal.ink(),
                dim: pal.dim(),
                acc: pal.acc(),
                ok: pal.ok(),
                err: pal.err(),
                plan: bold(pal.dim()),
            }
        } else {
            // NO_COLOR: shapes, bold and dim only.
            let plain = Style::default();
            Self {
                ink: plain,
                dim: plain.add_modifier(Modifier::DIM),
                acc: plain,
                ok: plain,
                err: plain,
                plan: bold(plain),
            }
        }
    }
}

fn span(text: impl Into<String>, style: Style) -> Span<'static> {
    Span::styled(text.into(), style)
}

/// The keys after a text they stand apart from.
fn keys_spans(keys: &[KeyHint], st: &Styles, out: &mut Vec<Span<'static>>) {
    push_keys("  ", keys, st, out);
}

/// The keys as the next parts of the text before them.
fn joined_keys(keys: &[KeyHint], st: &Styles, out: &mut Vec<Span<'static>>) {
    push_keys(" · ", keys, st, out);
}

fn push_keys(first: &str, keys: &[KeyHint], st: &Styles, out: &mut Vec<Span<'static>>) {
    for (i, hint) in keys.iter().enumerate() {
        out.push(span(if i == 0 { first } else { " · " }, st.dim));
        out.push(span(hint.key.clone(), st.ink));
        if !hint.action.is_empty() {
            out.push(span(format!(" {}", hint.action), st.dim));
        }
    }
}

fn left_spans(slot: &LeftSlot, st: &Styles) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    match slot {
        LeftSlot::Empty => {}
        LeftSlot::Working(elapsed) => {
            out.push(span("◉", st.acc));
            out.push(span(
                format!(
                    " working · {} · {} stop",
                    format_clock(*elapsed),
                    key_hint_text("app.interrupt")
                ),
                st.dim,
            ));
        }
        LeftSlot::Waiting(what, elapsed) => {
            out.push(span("◉", st.acc));
            out.push(span(
                format!(" waiting for {what} · {}", format_clock(*elapsed)),
                st.dim,
            ));
        }
        LeftSlot::Inside(inside) => {
            out.extend(state_spans(inside.state));
            out.push(span(inside.words.clone(), st.dim));
        }
        LeftSlot::KeepsRunning(words) => {
            out.push(span("◉", st.acc));
            out.push(span(format!(" {words}"), st.dim));
        }
        LeftSlot::Following(pid) => {
            out.push(span("◉", st.acc));
            let who = if *pid == 0 {
                "another process".to_string()
            } else {
                format!("pid {pid}")
            };
            out.push(span(format!(" following {who}"), st.dim));
        }
        LeftSlot::Turn(turn, jobs) => {
            let (glyph, glyph_style, word) = match turn.outcome {
                TurnOutcome::Done => ("●", st.ok, "done"),
                TurnOutcome::Failed => ("⊗", st.err, "failed"),
                TurnOutcome::Stopped => ("⊗", st.dim, "stopped"),
            };
            out.push(span(glyph, glyph_style));
            let mut text = format!(" {word} · {}", format_took(turn.elapsed));
            if turn.tokens > 0 {
                text.push_str(" · ");
                text.push_str(&format_tokens(turn.tokens));
            }
            out.push(span(text, st.dim));
            if turn.failed_calls > 0 {
                out.push(span(" · ", st.dim));
                let noun = if turn.failed_calls == 1 {
                    "call"
                } else {
                    "calls"
                };
                out.push(span(format!("{} failed {noun}", turn.failed_calls), st.dim));
            }
            if *jobs > 0 {
                let words = if *jobs == 1 {
                    " · 1 job still runs".to_string()
                } else {
                    format!(" · {jobs} jobs still run")
                };
                out.push(span(words, st.dim));
            }
        }
        LeftSlot::NotSignedIn => {
            out.push(span("⊗", st.err));
            out.push(span(" not signed in", st.dim));
            out.push(span("  /login", st.ink));
        }
        LeftSlot::ExtraUsage => {
            out.push(span("extra usage", st.dim));
            out.push(span("  ", st.dim));
            out.push(span("/settings", st.ink));
        }
        LeftSlot::Notice(notice) => match notice.level {
            NoticeLevel::Info => {
                out.push(span(notice.message.clone(), st.ink));
                keys_spans(&notice.keys, st, &mut out);
            }
            NoticeLevel::Warning => {
                // A warning is not blocking: its first row is ink bold.
                out.push(span(
                    notice.message.clone(),
                    st.ink.add_modifier(Modifier::BOLD),
                ));
                keys_spans(&notice.keys, st, &mut out);
            }
            NoticeLevel::Action => {
                out.push(span("⊗", st.err));
                out.push(span(format!(" {}", notice.message), st.dim));
                keys_spans(&notice.keys, st, &mut out);
            }
        },
        LeftSlot::Scroll(scroll) => {
            let mut text = format!(
                "scrolled {}–{} of {}",
                scroll.top, scroll.bottom, scroll.total
            );
            if scroll.new_below > 0 {
                text.push_str(&format!(" · ↓ {} new", scroll.new_below));
            }
            out.push(span(text, st.dim));
            keys_spans(&scroll.keys, st, &mut out);
        }
        LeftSlot::Search(search) => {
            out.push(span("search", st.dim));
            if !search.query.is_empty() {
                out.push(span(" ", st.dim));
                out.push(span(search.query.clone(), st.ink));
                let found = match (search.count, search.index) {
                    (0, _) => "no matches".to_string(),
                    (1, _) => "1 match".to_string(),
                    (n, 0) => format!("{n} matches"),
                    (n, i) => format!("{i} of {n}"),
                };
                out.push(span(format!(" {found}"), st.dim));
            }
            joined_keys(&search.keys, st, &mut out);
        }
    }
    out
}

/// The last right-slot drop stage. Stage 0 shows everything; each later stage
/// drops one more part, in the spec's order: cost (1), session name (2), the
/// word `context` with the percent kept (3), model effort (4); then, beyond
/// the spec so the row always fits, the model (5) and the context percent
/// (6). `plan` and `no asking` never drop: both change what a call may do.
const LAST_STAGE: usize = 6;
/// The last stage the spec names (model effort dropped).
const LAST_BASIC_STAGE: usize = 4;
/// The narrowest line that also names the shell jobs that still run.
const JOBS_MIN_WIDTH: usize = 80;
/// Columns the left slot keeps when the right slot has to drop past the spec.
const MIN_LEFT: usize = 10;

fn right_spans(data: &StatusLineData, stage: usize, st: &Styles) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    if data.plan_mode {
        out.push(span("plan", st.plan));
        out.push(span(" · ", st.dim));
    }
    if stage < 2 {
        if let Some(session) = data.session.as_ref().filter(|s| !s.is_empty()) {
            parts.push(session.clone());
        }
    }
    if !data.signed_out {
        if stage < 5 {
            if let Some(model) = data.model.as_ref().filter(|m| !m.is_empty()) {
                let effort = data.effort.as_ref().filter(|e| !e.is_empty());
                match effort {
                    Some(effort) if stage < 4 => parts.push(format!("{model} {effort}")),
                    _ => parts.push(model.clone()),
                }
            }
        }
        if stage < 6 {
            let pct = data.context_percent.map(f64::round).filter(|p| *p >= 1.0);
            if let Some(pct) = pct {
                if stage < 3 {
                    parts.push(format!("{pct:.0}% context"));
                } else {
                    parts.push(format!("{pct:.0}%"));
                }
            }
        }
        if stage < 1 {
            if let Some(cost) = data.cost.and_then(format_cost) {
                parts.push(cost);
            }
        }
    }
    if data.extra_usage && data.last_turn.is_some() && stage < 2 {
        parts.push("extra usage".to_string());
    }
    if data.skip_permissions {
        parts.push("no asking".to_string());
    }
    out.push(span(parts.join(" · "), st.dim));
    out
}

/// The status line as spans: one pad column at each edge, the right slot
/// flush right. When the slots do not fit with a two-column gap, the right
/// slot drops parts in the narrow order; at the last stage the left slot is
/// cut with `…`.
pub fn status_line_spans(data: &StatusLineData, width: usize, pal: &Palette) -> Vec<Span<'static>> {
    // The jobs that still run are in the task pane too, so they give way first.
    if data.jobs_running > 0 && width < JOBS_MIN_WIDTH {
        let mut data = data.clone();
        data.jobs_running = 0;
        return status_line_spans(&data, width, pal);
    }
    let st = Styles::new(pal);
    let left = left_spans(&data.left_slot(), &st);
    let left_width = spans_width(&left);
    let inner = width.saturating_sub(2 * PAD);
    let reserved = if left_width > 0 { left_width + GAP } else { 0 };

    let mut stage_used = LAST_STAGE;
    let mut fitted = false;
    for stage in 0..=LAST_STAGE {
        if spans_width(&right_spans(data, stage, &st)) + reserved <= inner {
            stage_used = stage;
            fitted = true;
            break;
        }
    }
    if !fitted {
        // Nothing fits whole: keep the left slot readable. Use the first of
        // the last stages that leaves it MIN_LEFT columns.
        stage_used = (LAST_BASIC_STAGE..=LAST_STAGE)
            .find(|stage| {
                let width = spans_width(&right_spans(data, *stage, &st));
                inner >= width + GAP + MIN_LEFT
            })
            .unwrap_or(LAST_STAGE);
    }
    let right = right_spans(data, stage_used, &st);
    let right_width = spans_width(&right);

    let mut row = vec![span(" ".repeat(PAD), Style::default())];
    if fitted {
        row.extend(left);
        let gap = inner - left_width - right_width;
        row.push(span(" ".repeat(gap), Style::default()));
        row.extend(right);
    } else if right_width + GAP < inner {
        row.extend(truncate_spans(left, inner - right_width - GAP, "…"));
        row.push(span(" ".repeat(GAP), Style::default()));
        row.extend(right);
    } else {
        row.extend(truncate_spans(right, inner, "…"));
    }
    row.push(span(" ".repeat(PAD), Style::default()));
    row
}

/// The status line as plain text, for tests and logs.
pub fn status_line_text(data: &StatusLineData, width: usize, pal: &Palette) -> String {
    status_line_spans(data, width, pal)
        .iter()
        .map(|s| s.content.as_ref())
        .collect()
}

/// The status line as one ANSI row `width` columns wide.
pub fn status_line_ansi(data: &StatusLineData, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let data = data.clone();
    let mut row = status_line_component(data);
    row.render(width.min(u16::MAX as usize) as u16)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// The live status line: one row drawn from the data the mode refreshes.
pub struct StatusLineView {
    data: Rc<RefCell<StatusLineData>>,
}

impl StatusLineView {
    pub fn new(data: Rc<RefCell<StatusLineData>>) -> Self {
        Self { data }
    }
}

impl Component for StatusLineView {
    fn render(&mut self, width: u16) -> Vec<String> {
        vec![status_line_ansi(&self.data.borrow(), width as usize)]
    }
}

/// The status line as a one-row component for a fixed snapshot of `data`.
pub fn status_line_component(
    data: StatusLineData,
) -> RatatuiComponent<impl FnMut(Rect, &mut Buffer)> {
    RatatuiComponent::new(1, move |area: Rect, buf: &mut Buffer| {
        let pal = Palette::current();
        let spans = status_line_spans(&data, usize::from(area.width), &pal);
        buf.set_line(area.x, area.y, &Line::from(spans), area.width);
    })
}
