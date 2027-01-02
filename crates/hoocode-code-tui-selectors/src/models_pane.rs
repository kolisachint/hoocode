//! The `/model` pane: one row for each kind of work, with the model the person
//! chose for it. The pane keeps no settings: its owner hands in the rows, and
//! saves what a [`ModelsPaneEvent`] asks for.

use hoocode_ai_models::get_supported_thinking_levels;
use hoocode_ai_types::{Model, ThinkingLevel};
use hoocode_code_settings::Job;
use hoocode_code_tui_keybindings::{key_hint_text, key_pair_hint};
use hoocode_code_tui_widgets::console::{hints as hints_line, Console};
use hoocode_code_tui_widgets::pane::MAX_HINTS;
use hoocode_tui_components::PickerCursor;
use hoocode_tui_keys::get_keybindings;
use hoocode_tui_ratatui::{bold, Line, Palette, Span};
use hoocode_tui_render::Component;
use hoocode_tui_util::{truncate_at_word, visible_width};

/// From this width a row also says what the work is.
const WORK_MIN_WIDTH: usize = 80;
/// The cells the label takes, with the gap after it.
const LABEL_WIDTH: usize = 15;
/// The cells the model takes before the work, with the gap after it.
const MODEL_WIDTH: usize = 31;

/// A kind of work that has its own model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Work {
    /// The chat the person types in.
    Main,
    /// Work an agent does.
    Agent(Job),
    Picture,
    Video,
}

impl Work {
    /// Every row, in the pane's order.
    pub const ALL: [Work; 6] = [
        Work::Main,
        Work::Agent(Job::LookUp),
        Work::Agent(Job::Build),
        Work::Agent(Job::Hard),
        Work::Picture,
        Work::Video,
    ];

    /// The row's name.
    pub fn label(self) -> &'static str {
        match self {
            Work::Main => "Main chat",
            Work::Agent(Job::LookUp) => "Look-ups",
            Work::Agent(Job::Build) => "Building",
            Work::Agent(Job::Hard) => "Hard problems",
            Work::Picture => "Pictures",
            Work::Video => "Video",
        }
    }

    /// What the work is, in a few words.
    fn about(self) -> &'static str {
        match self {
            Work::Main => "you type here",
            Work::Agent(Job::LookUp) => "reading and searching",
            Work::Agent(Job::Build) => "edits, tests, commands",
            Work::Agent(Job::Hard) => "design, reviews, after 2 failed tries",
            Work::Picture | Work::Video => "asks before each one",
        }
    }

    /// What the reset key does to the row; `None` when it has nothing to go back to.
    fn reset_hint(self) -> Option<&'static str> {
        match self {
            Work::Main => None,
            Work::Agent(_) => Some("same as main"),
            Work::Picture | Work::Video => Some("pick for me"),
        }
    }
}

/// What a row shows for its model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowModel {
    /// The model in use, and its effort when one is set.
    Set { id: String, effort: Option<String> },
    /// The model in use, chosen by hoocode: the person set none.
    Found(String),
    /// A model is set, and its login is gone.
    LoggedOut(String),
    /// None is set: the work runs on the main chat's model.
    SameAsMain,
    /// None can be used; `hint` says what would change that.
    None { hint: String },
}

/// The effort after `current` among the levels `model` has; past the last it is
/// unset (`None`). An unset or unknown `current` starts at the first level.
pub fn next_effort(current: Option<&str>, model: &Model) -> Option<String> {
    let levels = get_supported_thinking_levels(model);
    let names: Vec<&str> = levels.iter().map(ThinkingLevel::as_str).collect();
    match current.and_then(|c| names.iter().position(|name| *name == c)) {
        Some(index) => names.get(index + 1),
        None => names.first(),
    }
    .map(|name| name.to_string())
}

/// What the pane asks its owner to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelsPaneEvent {
    /// Pick another model for this work.
    Change(Work),
    /// Step this work's effort.
    Effort(Work),
    /// Forget this work's model.
    Reset(Work),
    Close,
}

/// The pane.
pub struct ModelsPane {
    rows: Vec<(Work, RowModel)>,
    cursor: PickerCursor,
    events: Vec<ModelsPaneEvent>,
}

impl ModelsPane {
    /// The pane over `rows`, with `at`'s row selected.
    pub fn new(rows: Vec<(Work, RowModel)>, at: Work) -> Self {
        let mut cursor = PickerCursor::new(rows.len(), Work::ALL.len());
        cursor.select(rows.iter().position(|(work, _)| *work == at).unwrap_or(0));
        Self {
            rows,
            cursor,
            events: Vec::new(),
        }
    }

    /// The rows after a change; the selection stays.
    pub fn set_rows(&mut self, rows: Vec<(Work, RowModel)>) {
        self.rows = rows;
    }

    /// Events since the last call.
    pub fn take_events(&mut self) -> Vec<ModelsPaneEvent> {
        std::mem::take(&mut self.events)
    }

    fn selected(&self) -> Option<&(Work, RowModel)> {
        self.rows.get(self.cursor.selected())
    }

    /// Whether the row has an effort to step: a chat model of its own.
    fn has_effort(row: &(Work, RowModel)) -> bool {
        matches!(row, (Work::Main | Work::Agent(_), RowModel::Set { .. }))
    }

    /// Whether the row has a model of its own to forget.
    fn can_reset((work, model): &(Work, RowModel)) -> bool {
        work.reset_hint().is_some()
            && matches!(model, RowModel::Set { .. } | RowModel::LoggedOut(_))
    }

    fn row(work: Work, model: &RowModel, width: usize, wide: bool, pal: &Palette) -> Line<'static> {
        let mut about = work.about().to_string();
        let (name, fact) = match model {
            RowModel::Set { id, effort } => (id.as_str(), effort.as_deref().unwrap_or("")),
            RowModel::Found(id) => (id.as_str(), "picked for you"),
            RowModel::LoggedOut(id) => (id.as_str(), "log in to use"),
            RowModel::SameAsMain => ("", "same as main chat"),
            RowModel::None { hint } => {
                about = hint.clone();
                ("", "none")
            }
        };
        let logged_out = matches!(model, RowModel::LoggedOut(_));
        let room = if wide {
            MODEL_WIDTH - 2
        } else {
            width.saturating_sub(LABEL_WIDTH)
        };
        let fact_width = visible_width(fact);
        let gap = usize::from(!name.is_empty() && !fact.is_empty());
        let name = truncate_at_word(name, room.saturating_sub(fact_width + gap));
        let used = visible_width(&name) + gap + fact_width;
        let label = work.label();
        let mut spans = vec![
            Span::styled(label.to_string(), bold(pal.ink())),
            Span::raw(" ".repeat(LABEL_WIDTH.saturating_sub(visible_width(label)))),
            Span::styled(name, pal.ink()),
            Span::raw(" ".repeat(gap)),
            Span::styled(
                fact.to_string(),
                if logged_out {
                    bold(pal.ink())
                } else {
                    pal.dim()
                },
            ),
        ];
        if wide {
            spans.push(Span::raw(" ".repeat(MODEL_WIDTH.saturating_sub(used))));
            spans.push(Span::styled(about, pal.dim()));
        }
        Line::from(spans)
    }
}

impl Component for ModelsPane {
    fn render(&mut self, width: u16) -> Vec<String> {
        let pal = Palette::current();
        let width = width as usize;
        let wide = width >= WORK_MIN_WIDTH;
        let about = if wide {
            "one model for each kind of work"
        } else {
            ""
        };
        let mut console = Console::new("Models · /model", about);
        let row_width = console.row_width(width);
        console.rows = self
            .rows
            .iter()
            .map(|(work, model)| Self::row(*work, model, row_width, wide, &pal))
            .collect();
        console.selected = Some(self.cursor.selected());
        let mut hints = vec![
            (key_pair_hint("tui.select.up", "tui.select.down"), "move"),
            (key_hint_text("tui.select.confirm"), "change"),
        ];
        if let Some(row) = self.selected() {
            if Self::has_effort(row) {
                hints.push((key_hint_text("app.models.effort"), "effort"));
            }
            if let Some(reset) = row.0.reset_hint().filter(|_| Self::can_reset(row)) {
                hints.push((key_hint_text("app.models.reset"), reset));
            }
        }
        hints.push((key_hint_text("tui.select.cancel"), "close"));
        if hints.len() > MAX_HINTS {
            // The arrows say it least: they move in every list.
            hints.remove(0);
        }
        let pairs: Vec<(&str, &str)> = hints.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        console.hint = hints_line(&pairs);
        console.render(width)
    }

    fn handle_input(&mut self, data: &str) {
        let kb = get_keybindings();
        if self.cursor.handle_query_key(data, &kb) {
            return;
        }
        if kb.matches(data, "app.list.down") {
            self.cursor.step(1);
            return;
        }
        if kb.matches(data, "app.list.up") {
            self.cursor.step(-1);
            return;
        }
        if kb.matches(data, "tui.select.cancel") || kb.matches(data, "app.list.close") {
            self.events.push(ModelsPaneEvent::Close);
            return;
        }
        let Some(row) = self.selected() else {
            return;
        };
        let event = if kb.matches(data, "tui.select.confirm") {
            ModelsPaneEvent::Change(row.0)
        } else if kb.matches(data, "app.models.effort") && Self::has_effort(row) {
            ModelsPaneEvent::Effort(row.0)
        } else if kb.matches(data, "app.models.reset") && Self::can_reset(row) {
            ModelsPaneEvent::Reset(row.0)
        } else {
            return;
        };
        self.events.push(event);
    }

    fn is_focusable(&self) -> bool {
        true
    }
}
