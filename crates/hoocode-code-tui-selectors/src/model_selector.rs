//! The `/model` picker, hoocode `components/model-selector.ts`.
//!
//! Adaptations: the original loads the available models itself (refreshing
//! the registry first) and saves the pick as the new default before calling
//! back; here the owner hands in what it loaded, and does the save when the
//! [`ModelSelectorEvent::Select`] arrives.

use hoocode_code_tui_keybindings::{key_hint_text, key_pair_hint};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use hoocode_ai_models::models_are_equal;
use hoocode_ai_types::Model;
use hoocode_code_tui_theme::style_input;
use hoocode_code_tui_widgets::console::{query_row, Console};
use hoocode_tui_components::{Input, PickerCursor};
use hoocode_tui_fuzzy::fuzzy_filter;
use hoocode_tui_keys::get_keybindings;
use hoocode_tui_ratatui::{bold, Line, Palette, Span};
use hoocode_tui_render::Component;

use crate::config_selector::locale_compare;

const MAX_VISIBLE: usize = 10;

/// The `/model` row a picker chooses for.
#[derive(Debug, Clone, Default)]
pub struct PickFor {
    /// The row's name (`Pictures`).
    pub row: String,
    /// What the listed models can do (`can make pictures`); empty for any chat model.
    pub can: String,
    /// What a model can do for this work, by `provider/id`, in place of its
    /// price and context. A model with facts has no detail column.
    pub facts: HashMap<String, String>,
    /// The models (`provider/id`) whose login is missing.
    pub logged_out: HashSet<String>,
}

/// What the picker asks its owner to do.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelSelectorEvent {
    Select(Box<Model>),
    Cancel,
}

struct State {
    current: Option<Model>,
    all: Vec<Model>,
    /// The `/model` row this is for; `None` lists models on their own.
    pick_for: Option<PickFor>,
    filtered: Vec<Model>,
    cursor: PickerCursor,
    error: Option<String>,
    /// Providers whose stored OAuth token has expired (see `set_expired_providers`).
    expired: HashSet<String>,
    /// Whether the picker has focus: the query caret draws while set.
    focused: bool,
}

impl State {
    /// The facts of the work the picker is for, when it has its own.
    fn facts(&self) -> Option<&PickFor> {
        self.pick_for.as_ref().filter(|p| !p.facts.is_empty())
    }

    /// `filterModels`.
    fn filter(&mut self, query: &str) {
        self.filtered = if query.is_empty() {
            self.all.to_vec()
        } else {
            fuzzy_filter(&self.all, query, |m| {
                let (id, provider) = (&m.id, &m.provider);
                format!("{id} {provider} {provider}/{id} {provider} {id}")
            })
        };
        self.cursor.set_query(self.filtered.len());
    }

    /// The title facts: how many models are listed (`2 of 3 models`), and what
    /// they can do (`4 can make pictures`).
    fn count_text(&self, query: &str) -> String {
        let total = self.all.len();
        let can = self.pick_for.as_ref().map_or("", |p| p.can.as_str());
        match (query.is_empty(), can) {
            (true, "") => models_text(total),
            (true, can) => format!("{total} {can}"),
            (false, _) => format!("{} of {total}", models_text(self.filtered.len())),
        }
    }

    /// Rows below the list: the scroll position, errors, and a note when
    /// nothing matches.
    fn bottom_rows(&self, pal: &Palette) -> Vec<Line<'static>> {
        let mut rows = Vec::new();
        if let Some(footer) = self.cursor.footer() {
            rows.push(Line::from(vec![Span::styled(
                format!("  {footer}"),
                pal.dim(),
            )]));
        }
        if let Some(error) = &self.error {
            for line in error.split('\n') {
                rows.push(Line::from(vec![Span::styled(
                    (*line).to_string(),
                    pal.err(),
                )]));
            }
        } else if self.filtered.is_empty() {
            rows.push(Line::from(vec![Span::styled(
                "No matching models",
                pal.dim(),
            )]));
        }
        rows
    }

    /// The detail column for the selected model: its id and state, then
    /// provider, context, price and thinking support.
    fn detail_rows(&self, pal: &Palette) -> Vec<Line<'static>> {
        if self.error.is_some() || self.facts().is_some() {
            return Vec::new();
        }
        let Some(model) = self.filtered.get(self.cursor.selected()) else {
            return Vec::new();
        };
        let mut head = vec![Span::styled(model.id.clone(), pal.ink())];
        if self.expired.contains(&model.provider) {
            head.push(Span::styled("  expired".to_string(), bold(pal.ink())));
        } else if models_are_equal(self.current.as_ref(), Some(model)) {
            head.push(Span::styled("  in use".to_string(), pal.dim()));
        }
        let fact = |label: &str, value: String| {
            Line::from(vec![
                Span::styled(format!("{label:<10}"), pal.dim()),
                Span::styled(value, pal.ink()),
            ])
        };
        let mut rows = vec![Line::from(head)];
        if model.name != model.id {
            rows.push(fact("name", model.name.clone()));
        }
        rows.push(fact("provider", model.provider.clone()));
        rows.push(fact("context", format_context(model.context_window)));
        rows.push(fact("price", format_price(&model.cost)));
        rows.push(fact(
            "thinking",
            if model.reasoning {
                "supported".to_string()
            } else {
                "fixed".to_string()
            },
        ));
        rows
    }
}

/// `1 model`, `N models`.
fn models_text(count: usize) -> String {
    if count == 1 {
        "1 model".to_string()
    } else {
        format!("{count} models")
    }
}

/// One model row (content only; the console adds the ` › ` marker or
/// gutter and the selection band): `● id  provider · price · ctx · thinking`.
/// The mark carries the state (`●` the model in use, `○` the rest). The
/// provider is primary and never drops; the price, context and thinking are
/// secondary and drop right-to-left (thinking first, then context, then
/// price), all before the id cuts, so the id stays whole and the same id
/// from two providers reads as two rows. A model whose login expired says
/// so as fact text (`expired`, ink bold), never colour alone.
fn model_row(model: &Model, expired: bool, current: Option<&Model>, width: usize) -> Line<'static> {
    let pal = Palette::current();
    let mut primary = vec![(model.provider.clone(), pal.dim())];
    if expired {
        primary.push(("expired".to_string(), bold(pal.ink())));
    }
    let thinking = if model.reasoning { "thinking" } else { "fixed" };
    let secondary = vec![
        (format_price(&model.cost), pal.dim()),
        (format_context(model.context_window), pal.dim()),
        (thinking.to_string(), pal.dim()),
    ];
    crate::framed_list::picker_row(
        models_are_equal(current, Some(model)) && !expired,
        &model.id,
        "",
        primary,
        secondary,
        width,
        &pal,
    )
}

/// A row of a picker that lists what each model can do for one kind of work:
/// `● id  provider · create, edit`, or `log in to use` when the login is missing.
fn fact_row(model: &Model, pick: &PickFor, current: Option<&Model>, width: usize) -> Line<'static> {
    let pal = Palette::current();
    let reference = format!("{}/{}", model.provider, model.id);
    let primary = vec![(model.provider.clone(), pal.dim())];
    let fact = if pick.logged_out.contains(&reference) {
        ("log in to use".to_string(), bold(pal.ink()))
    } else {
        let fact = pick.facts.get(&reference).cloned().unwrap_or_default();
        (fact, pal.dim())
    };
    crate::framed_list::picker_row(
        models_are_equal(current, Some(model)),
        // A hosted id is a path; its last part is the model.
        model.id.rsplit('/').next().unwrap_or(&model.id),
        "",
        primary,
        vec![fact],
        width,
        &pal,
    )
}

/// `200k` for a 200,000-token window, the raw count below a thousand.
fn format_context(window: u64) -> String {
    if window >= 1000 {
        format!("{}k", window / 1000)
    } else {
        format!("{window}")
    }
}

/// `$in / $out` per 1M tokens, or `free` where the catalog prices nothing.
fn format_price(cost: &hoocode_ai_types::ModelCost) -> String {
    if cost.input == 0.0 && cost.output == 0.0 {
        return "free".to_string();
    }
    format!("${:.2} / ${:.2}", cost.input, cost.output)
}

/// `ModelSelectorComponent`: a searchable model list.
pub struct ModelSelectorComponent {
    search: Rc<RefCell<Input>>,
    state: Rc<RefCell<State>>,
    events: Vec<ModelSelectorEvent>,
    submitted: Rc<RefCell<bool>>,
}

impl ModelSelectorComponent {
    /// `available` is the registry's models with configured auth, or why they
    /// could not be listed; `load_error` is a models.json problem (built-ins
    /// still list).
    pub fn new(
        current: Option<Model>,
        available: Result<Vec<Model>, String>,
        load_error: Option<String>,
        initial_search: Option<&str>,
    ) -> Self {
        let (all, error) = match available {
            Ok(models) => {
                let mut sorted = models;
                // Current model first, then by provider (a stable sort).
                sorted.sort_by(|a, b| {
                    let a_current = models_are_equal(current.as_ref(), Some(a));
                    let b_current = models_are_equal(current.as_ref(), Some(b));
                    b_current
                        .cmp(&a_current)
                        .then_with(|| locale_compare(&a.provider, &b.provider))
                });
                (sorted, load_error)
            }
            Err(error) => (Vec::new(), Some(error)),
        };
        let mut state = State {
            current,
            all,
            pick_for: None,
            filtered: Vec::new(),
            cursor: PickerCursor::new(0, MAX_VISIBLE),
            error,
            expired: HashSet::new(),
            focused: false,
        };
        state.filtered = state.all.to_vec();
        state.cursor.reset(state.filtered.len());
        let current_row = state
            .filtered
            .iter()
            .position(|m| models_are_equal(state.current.as_ref(), Some(m)))
            .unwrap_or(0);
        state.cursor.select(current_row);

        let mut input = Input::new();
        style_input(&mut input);
        if let Some(search) = initial_search.filter(|s| !s.is_empty()) {
            input.set_value(search);
            state.filter(search);
        }
        let submitted: Rc<RefCell<bool>> = Rc::default();
        let flag = submitted.clone();
        input.on_submit = Some(Box::new(move |_: &str| *flag.borrow_mut() = true));
        let search = Rc::new(RefCell::new(input));
        let state = Rc::new(RefCell::new(state));
        Self {
            search,
            state,
            events: Vec::new(),
            submitted,
        }
    }

    /// Marks the models of these providers `expired`: their stored OAuth token
    /// needs a refresh. The marker only; the picker never refreshes.
    pub fn set_expired_providers(&mut self, providers: impl IntoIterator<Item = String>) {
        self.state.borrow_mut().expired = providers.into_iter().collect();
    }

    /// Makes this the picker of one `/model` row: the title names the row, and
    /// models whose login is missing go last.
    pub fn for_row(self, pick_for: PickFor) -> Self {
        {
            let mut state = self.state.borrow_mut();
            state.all.sort_by_key(|m| {
                pick_for
                    .logged_out
                    .contains(&format!("{}/{}", m.provider, m.id))
            });
            state.pick_for = Some(pick_for);
            let query = self.search_value();
            state.filter(&query);
            let at = state
                .filtered
                .iter()
                .position(|m| models_are_equal(state.current.as_ref(), Some(m)));
            state.cursor.select(at.unwrap_or(0));
        }
        self
    }

    /// Events since the last call.
    pub fn take_events(&mut self) -> Vec<ModelSelectorEvent> {
        std::mem::take(&mut self.events)
    }

    /// The query line.
    pub fn search_value(&self) -> String {
        self.search.borrow().get_value().to_string()
    }

    fn select_current(&mut self) {
        let state = self.state.borrow();
        if let Some(model) = state.filtered.get(state.cursor.selected()) {
            self.events
                .push(ModelSelectorEvent::Select(Box::new(model.clone())));
        }
    }
}

impl Component for ModelSelectorComponent {
    /// The Models pane: the model rows with ` › ` on the selection band, the
    /// selected model's detail beside them (below at narrow widths), the
    /// filter row and the hint row. Keys and filtering are unchanged.
    fn render(&mut self, width: u16) -> Vec<String> {
        let pal = Palette::current();
        let state = self.state.borrow();
        let search = self.search.borrow();
        let query = search.get_value().to_string();
        let name = match &state.pick_for {
            Some(pick) => format!("Models · › {}", pick.row),
            None => "Models · /model".to_string(),
        };
        let mut console = Console::new(name, state.count_text(&query));
        console.query = Some(query_row(&query, state.focused));
        let expired = state.expired.clone();
        let current = state.current.clone();
        console.detail = state.detail_rows(&pal);
        // The detail is set before the rows: a split narrows the list
        // column, and rows are built to that width.
        let row_width = console.row_width(width as usize);
        let selected = state.cursor.selected();
        console.rows = state
            .filtered
            .iter()
            .map(|model| match state.facts() {
                Some(pick) => fact_row(model, pick, current.as_ref(), row_width),
                None => model_row(
                    model,
                    expired.contains(&model.provider),
                    current.as_ref(),
                    row_width,
                ),
            })
            .collect();
        console.selected = (!state.filtered.is_empty()).then_some(selected);
        console.max_visible = Some(state.cursor.max_visible());
        console.bottom = state.bottom_rows(&pal);
        let (pick, close) = match state.pick_for {
            Some(_) => ("use it", "back"),
            None => ("pick", "close"),
        };
        console.set_hints(
            &[
                (
                    key_pair_hint("tui.select.up", "tui.select.down").as_str(),
                    "move",
                ),
                (key_hint_text("tui.select.confirm").as_str(), pick),
                (key_hint_text("tui.select.cancel").as_str(), close),
            ],
            false,
        );
        console.render(width as usize)
    }

    fn handle_input(&mut self, data: &str) {
        let kb = get_keybindings();
        let navigated = self.state.borrow_mut().cursor.handle_query_key(data, &kb);
        if navigated {
            return;
        }
        if kb.matches(data, "tui.select.confirm") {
            self.select_current();
        } else if kb.matches(data, "tui.select.cancel") {
            self.events.push(ModelSelectorEvent::Cancel);
        } else {
            self.search.borrow_mut().handle_input_with(data, &kb);
            if std::mem::take(&mut *self.submitted.borrow_mut()) {
                self.select_current();
            }
            let query = self.search_value();
            self.state.borrow_mut().filter(&query);
        }
    }

    fn invalidate(&mut self) {
        self.search.borrow_mut().invalidate();
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn set_focused(&mut self, focused: bool) {
        self.state.borrow_mut().focused = focused;
        self.search.borrow_mut().set_focused(focused);
    }
}
