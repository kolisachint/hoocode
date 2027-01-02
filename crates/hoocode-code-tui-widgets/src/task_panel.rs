//! The task pane: everything that runs, above the prompt.
//!
//! At rest it has one line of facts (`Tasks  21 agents · 2 shell jobs`, at
//! every level) and one row for each thing the person started, with how much
//! inside it is done and the newest thing that happens there. What has ended
//! leaves when the reply does, and a pane with nothing to show draws nothing.
//!
//! Up on the prompt's first line opens it ([`TaskPanelComponent::enter_from_below`]):
//! what has ended shows again, with timers, servers and the plan. There the
//! pick moves with Up and Down, Right opens the branch under the picked row
//! (one at a time) and Left folds it, Enter goes into the row, and `x` twice
//! stops it. Down past the last row, Esc or `ctrl+x g` goes back to the prompt.
//! A printable key the pane does not use goes back too, and is typed there.
//!
//! Each top row keeps its number while it is listed, and `ctrl+x` with that
//! number goes to it from anywhere ([`TaskPanelComponent::task_at`]).
//!
//! The same component lists what one agent started while the view is inside
//! that agent ([`TaskPanelComponent::set_place`]). The rows come from a
//! [`TaskList`]; what the app must do is queued as [`PanelEvent`]s.

use std::collections::HashMap;

use hoocode_code_task_store::{task_store, RowAction, Task, TaskKind};
use hoocode_code_tui_keybindings::{key_glyph_text, key_hint_text, key_pair_hint};
use hoocode_tui_keys::{get_keybindings, is_key_release};
use hoocode_tui_ratatui::{Line, Span};
use hoocode_tui_render::Component;
use hoocode_tui_util::{truncate_at_word, truncate_to_width, visible_width};

use crate::pane::{fit_hint_line, Chip, Pane, PaneStyle};
use crate::task_list::{row_line, Counts, Fold, Item, ItemState, Place, Showing, TaskList};

/// What the pane asks the app to do, read with [`TaskPanelComponent::take_events`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelEvent {
    /// Enter on a row that can be gone into.
    Open { task_id: u64 },
    /// Enter on a sign-in, or `x` twice on a shell job or a server's call. The store performs it.
    Perform { task_id: u64, action: RowAction },
    /// `x` twice on a running agent, at any level. `run_id` is its run.
    Cancel { run_id: String },
    /// Back to the prompt.
    Exit,
    /// A printable key the pane does not use: it is typed into the prompt.
    Type(String),
}

/// A single printable character (no control character, no escape sequence).
fn is_printable(data: &str) -> bool {
    let mut chars = data.chars();
    matches!((chars.next(), chars.next()), (Some(ch), None) if !ch.is_control())
}

/// Most rows at rest.
const REST_ROWS: usize = 6;
/// Most rows of an open pane.
const OPEN_ROWS: usize = 14;

/// The rows a pane may take on a terminal `screen` rows tall: a quarter of it
/// at rest, half of it open.
fn row_cap(screen: u16, open: bool) -> usize {
    let screen = usize::from(screen);
    if open {
        (screen / 2).clamp(3, OPEN_ROWS)
    } else {
        (screen / 4).clamp(1, REST_ROWS)
    }
}

/// The numbers of the top rows. A row keeps its number while it is listed, and
/// counting starts at 1 again once none of them is left.
#[derive(Debug, Default)]
struct Numbers {
    by_id: HashMap<u64, usize>,
    last: usize,
}

impl Numbers {
    fn sync(&mut self, listed: &[u64]) {
        self.by_id.retain(|id, _| listed.contains(id));
        if self.by_id.is_empty() {
            self.last = 0;
        }
        for id in listed {
            if !self.by_id.contains_key(id) {
                self.last += 1;
                self.by_id.insert(*id, self.last);
            }
        }
    }

    fn at(&self, number: usize) -> Option<u64> {
        self.by_id
            .iter()
            .find(|(_, n)| **n == number)
            .map(|(id, _)| *id)
    }
}

/// Whether `x` can stop a row: a shell job or a call this process started, or
/// an agent that runs at any level.
fn can_stop(task: &Task) -> bool {
    (task.action == Some(RowAction::Abort) && task.reported_by.is_none())
        || (task.kind() == TaskKind::Subagent && task.status.is_active() && task.agent.is_some())
}

/// Whether Enter goes into a row: an agent's own screen, or a job's output.
fn can_open(task: &Task) -> bool {
    match task.kind() {
        TaskKind::Subagent => task.agent.is_some(),
        TaskKind::Shell => task.key.is_some() && task.log_path.is_some(),
        _ => false,
    }
}

/// The terminal height assumed until the app sets one.
const DEFAULT_SCREEN_ROWS: u16 = 24;

/// The keys the pane answers to, in the order they are tried.
const PANEL_KEYS: [&str; 8] = [
    "app.panel.focus",
    "app.panel.unfold",
    "app.panel.fold",
    "app.panel.up",
    "app.panel.down",
    "app.panel.open",
    "app.panel.cancel",
    "app.panel.exit",
];

/// The task pane above the prompt.
pub struct TaskPanelComponent {
    hidden: bool,
    disposed: bool,
    ticking: bool,
    list: TaskList,
    place: Place,
    numbers: Numbers,
    /// The reply goes on (set by the app each pass).
    reply_open: bool,
    /// The pane has the keyboard.
    focused: bool,
    /// Opened by `/agents`: what runs first, and the command in the title.
    by_command: bool,
    /// The top row whose branch is open.
    unfolded: Option<u64>,
    /// The picked row's id, so a rebuild keeps the pick.
    selected: Option<u64>,
    /// The row whose stop is armed (one `x` pressed).
    confirming: Option<u64>,
    events: Vec<PanelEvent>,
    screen_rows: u16,
    /// The last output line of each shell job (set by the app).
    job_lines: HashMap<u64, String>,
}

impl Default for TaskPanelComponent {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskPanelComponent {
    pub fn new() -> Self {
        Self {
            hidden: false,
            disposed: false,
            ticking: false,
            list: TaskList::default(),
            place: Place::Main,
            numbers: Numbers::default(),
            reply_open: false,
            focused: false,
            by_command: false,
            unfolded: None,
            selected: None,
            confirming: None,
            events: Vec::new(),
            screen_rows: DEFAULT_SCREEN_ROWS,
            job_lines: HashMap::new(),
        }
    }

    /// The terminal's height, which caps the rows.
    pub fn set_screen_rows(&mut self, rows: u16) {
        self.screen_rows = rows;
    }

    /// Whether the reply goes on: what ends during it stays listed until it does.
    pub fn set_reply_open(&mut self, open: bool) {
        self.reply_open = open;
    }

    /// Lists what belongs to `place`: the main chat, or the inside of an agent.
    pub fn set_place(&mut self, place: Place) {
        if self.place != place {
            self.place = place;
            self.numbers = Numbers::default();
            self.unfolded = None;
            self.selected = None;
            self.confirming = None;
        }
    }

    pub fn place(&self) -> Place {
        self.place
    }

    /// The last output line of each shell job that has one.
    pub fn set_job_lines(&mut self, lines: HashMap<u64, String>) {
        self.job_lines = lines;
    }

    /// How much runs in the pane's place, at every level.
    pub fn counts(&mut self) -> Counts {
        self.sync();
        self.list.counts(self.place)
    }

    /// The list behind the pane, as the store has it now.
    pub fn list(&mut self) -> &TaskList {
        self.sync();
        &self.list
    }

    /// The highest number a row has, up to the nine that have a key.
    pub fn last_number(&mut self) -> usize {
        self.sync();
        self.numbers
            .by_id
            .values()
            .copied()
            .filter(|n| *n <= 9)
            .max()
            .unwrap_or(0)
    }

    /// The task a number goes to.
    pub fn task_at(&mut self, number: usize) -> Option<u64> {
        self.sync();
        self.numbers.at(number)
    }

    /// The row after `id` among the rows beside it that can be gone into,
    /// from the last back to the first.
    pub fn next_beside(&mut self, id: u64) -> Option<u64> {
        self.sync();
        let parent = self.list.task(id)?.parent_task_id;
        let place = parent.map_or(Place::Main, Place::Inside);
        let beside: Vec<u64> = self
            .list
            .tops(place)
            .iter()
            .copied()
            .filter(|id| self.list.task(*id).is_some_and(can_open))
            .collect();
        let at = beside.iter().position(|row| *row == id)?;
        Some(beside[(at + 1) % beside.len()]).filter(|next| *next != id)
    }

    pub fn is_shown(&self) -> bool {
        !self.hidden
    }

    /// `ctrl+x g`: shows or hides the pane. Returns whether it is shown now.
    pub fn toggle_shown(&mut self) -> bool {
        self.hidden = !self.hidden;
        !self.hidden
    }

    /// `ctrl+x g` on a pane that lists only what has ended: it shows that on
    /// its first row instead of hiding. `false` when there is something at rest.
    pub fn holds_only_ended(&mut self) -> bool {
        self.sync();
        !self.hidden && self.rows(false).is_empty() && self.can_focus()
    }

    /// Whether the pane has anything to list when it is open.
    pub fn can_focus(&mut self) -> bool {
        self.sync();
        !self.rows(true).is_empty() || !self.list.plan_items().is_empty()
    }

    /// Whether Up on the prompt's first line opens the pane: only when the
    /// person can see it there. The app adds its own scroll check.
    pub fn can_take_up(&mut self) -> bool {
        self.is_drawn()
    }

    /// Opens the pane from the prompt, on its last row. `false` when it is
    /// hidden or has nothing to list, so the prompt keeps the key.
    pub fn enter_from_below(&mut self) -> bool {
        self.sync();
        if self.hidden {
            return false;
        }
        let Some(last) = self.rows(true).last().map(|item| item.id) else {
            return false;
        };
        self.selected = Some(last);
        self.confirming = None;
        true
    }

    /// Opens the pane on its first row, with everything that has ended
    /// (`/agents`). `false` when there is nothing to list.
    pub fn enter_from_above(&mut self) -> bool {
        self.hidden = false;
        if !self.enter_from_below() {
            return false;
        }
        self.by_command = true;
        self.selected = self.rows(true).first().map(|item| item.id);
        true
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// The picked row's task, if any.
    pub fn picked(&mut self) -> Option<u64> {
        self.sync();
        let rows = self.rows(true);
        self.pick_in(&rows).map(|at| rows[at].id)
    }

    /// Takes back a queued [`PanelEvent::Exit`], so the app can return the
    /// keyboard before the next key of the same input batch.
    pub fn take_exit(&mut self) -> bool {
        let before = self.events.len();
        self.events.retain(|event| *event != PanelEvent::Exit);
        self.events.len() != before
    }

    /// The events queued by key handling since the last call, in order.
    pub fn take_events(&mut self) -> Vec<PanelEvent> {
        std::mem::take(&mut self.events)
    }

    /// Takes back the first queued [`PanelEvent::Type`], so the app can type
    /// the key into the prompt before the next key of the same input batch.
    pub fn take_typed(&mut self) -> Option<String> {
        let at = self
            .events
            .iter()
            .position(|event| matches!(event, PanelEvent::Type(_)))?;
        match self.events.remove(at) {
            PanelEvent::Type(text) => Some(text),
            _ => None,
        }
    }

    /// Whether the pane draws rows now.
    pub fn is_drawn(&mut self) -> bool {
        self.sync();
        !self.hidden && (self.focused || !self.rows(false).is_empty() || self.shows_plan())
    }

    /// Something runs: re-render every second for the clocks.
    pub fn ticking(&self) -> bool {
        self.ticking
    }

    /// Stop the clock. Call on teardown.
    pub fn dispose(&mut self) {
        self.disposed = true;
        self.ticking = false;
    }

    fn sync(&mut self) {
        self.list.sync(task_store());
        // Numbers go to the rows that show at rest: what the person started.
        let mut listed: Vec<u64> = self
            .list
            .items(&Showing {
                place: self.place,
                open: false,
                // A row that ended keeps its number until the list drops it.
                reply_open: true,
                ..Default::default()
            })
            .into_iter()
            .map(|item| item.id)
            .collect();
        // In the order they were started, wherever the list shows them.
        listed.sort_unstable();
        self.numbers.sync(&listed);
    }

    /// The plan shows at rest while the main chat works on it.
    fn shows_plan(&self) -> bool {
        self.place == Place::Main && self.list.plan().is_some()
    }

    fn rows(&self, open: bool) -> Vec<Item> {
        self.list.items(&Showing {
            place: self.place,
            reply_open: self.reply_open,
            open,
            unfolded: self.unfolded,
            numbers: Some(&self.numbers.by_id),
            job_lines: Some(&self.job_lines),
            running_first: self.by_command,
        })
    }

    /// The picked row's place in `rows`: the first row when the pick is gone.
    fn pick_in(&self, rows: &[Item]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let at = self
            .selected
            .and_then(|id| rows.iter().position(|item| item.id == id));
        Some(at.unwrap_or(0))
    }

    /// Moves the pick by `delta` rows. The ends hold; nothing wraps.
    fn move_pick(&mut self, delta: isize) {
        let rows = self.rows(true);
        let Some(at) = self.pick_in(&rows) else {
            return;
        };
        let next = (at as isize + delta).clamp(0, rows.len() as isize - 1) as usize;
        self.selected = Some(rows[next].id);
    }

    /// Right opens the branch of the picked top row, and folds any other.
    fn unfold_pick(&mut self) {
        let rows = self.rows(true);
        let Some(item) = self.pick_in(&rows).map(|at| &rows[at]) else {
            return;
        };
        if item.fold == Fold::Closed {
            self.unfolded = Some(item.id);
        }
    }

    /// Left folds the open branch the pick is in, and picks its top row.
    fn fold_pick(&mut self) {
        let Some(top) = self.unfolded.take() else {
            return;
        };
        let inside = self.selected.is_some_and(|id| {
            self.list
                .path(id)
                .iter()
                .any(|task| task.id == top && task.id != id)
        });
        if inside {
            self.selected = Some(top);
        }
    }

    /// `x`: the first press asks, the second stops. A row that cannot be
    /// stopped ignores it.
    fn stop_pick(&mut self, armed: Option<u64>) {
        let Some(task) = self
            .picked()
            .and_then(|id| self.list.task(id))
            .filter(|t| can_stop(t))
        else {
            return;
        };
        let id = task.id;
        if armed != Some(id) {
            self.confirming = Some(id);
            return;
        }
        self.events.push(match (&task.agent, task.kind()) {
            (Some(run_id), TaskKind::Subagent) => PanelEvent::Cancel {
                run_id: run_id.clone(),
            },
            _ => PanelEvent::Perform {
                task_id: id,
                action: RowAction::Abort,
            },
        });
    }

    /// Enter: signs in, or goes into the row. A timer, a server and a picture
    /// have nothing inside.
    fn open_pick(&mut self) {
        let Some(task) = self.picked().and_then(|id| self.list.task(id)) else {
            return;
        };
        let task_id = task.id;
        if task.action == Some(RowAction::Login) {
            self.events.push(PanelEvent::Perform {
                task_id,
                action: RowAction::Login,
            });
        } else if can_open(task) {
            self.events.push(PanelEvent::Open { task_id });
        }
    }

    fn handle_key(&mut self, data: &str) {
        self.sync();
        let kb = get_keybindings();
        let Some(id) = PANEL_KEYS.iter().copied().find(|id| kb.matches(data, id)) else {
            if is_printable(data) {
                self.confirming = None;
                self.events.push(PanelEvent::Type(data.to_string()));
            }
            return;
        };
        // Any key but `x` takes the question back, and Esc does only that.
        let armed = self
            .confirming
            .take()
            .filter(|id| self.list.task(*id).is_some_and(can_stop));
        match id {
            // A hidden pane gives the keyboard back.
            "app.panel.focus" => {
                self.toggle_shown();
                self.events.push(PanelEvent::Exit);
            }
            "app.panel.exit" if armed.is_some() => {}
            "app.panel.exit" => self.events.push(PanelEvent::Exit),
            "app.panel.up" => self.move_pick(-1),
            "app.panel.down" => {
                let rows = self.rows(true);
                if self.pick_in(&rows).is_none_or(|at| at + 1 == rows.len()) {
                    self.events.push(PanelEvent::Exit);
                } else {
                    self.move_pick(1);
                }
            }
            "app.panel.unfold" => self.unfold_pick(),
            "app.panel.fold" => self.fold_pick(),
            "app.panel.open" => self.open_pick(),
            "app.panel.cancel" => self.stop_pick(armed),
            _ => {}
        }
    }

    /// What the picked row's keys do, for the hint row.
    fn hints(&self, item: Option<&Item>) -> Vec<(String, &'static str)> {
        let mut keys = vec![(key_pair_hint("app.panel.up", "app.panel.down"), "move")];
        let task = item.and_then(|item| self.list.task(item.id));
        if let Some(task) = task {
            if task.action == Some(RowAction::Login) {
                keys.push((key_hint_text("app.panel.open"), "sign in"));
            } else if can_open(task) {
                keys.push((key_hint_text("app.panel.open"), "go in"));
            }
        }
        if self.unfolded.is_some() || item.is_some_and(|item| item.fold != Fold::None) {
            keys.push((key_pair_hint("app.panel.fold", "app.panel.unfold"), "fold"));
        }
        if task.is_some_and(can_stop) {
            keys.push((key_hint_text("app.panel.cancel"), "stop"));
        }
        keys.push((key_hint_text("app.panel.exit"), "back"));
        keys
    }

    /// The first line at rest: the facts, and how to get in on the right.
    fn rest_line(&self, rows: &[Item], inner: usize) -> Line<'static> {
        let st = PaneStyle::current();
        let (name, facts) = match self.place {
            Place::Main => ("Tasks", self.list.facts(self.place, self.reply_open)),
            Place::Inside(_) => ("Inside this agent", String::new()),
        };
        let used = visible_width(name) + 2 + visible_width(&facts);
        let mut spans = vec![
            Span::styled(
                name,
                st.text_style()
                    .add_modifier(hoocode_tui_ratatui::Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(facts, st.dim_style()),
        ];
        let highest = rows
            .iter()
            .filter_map(|item| item.number)
            .filter(|n| *n <= 9)
            .max();
        let up = key_glyph_text("app.panel.up");
        let go = highest.map(|n| {
            let first = key_hint_text("app.tasks.go1");
            match (n, first.strip_suffix('1')) {
                (1, _) | (_, None) => first.clone(),
                (_, Some(leader)) => format!("{leader}1-{n}"),
            }
        });
        // The pane is opened from the main prompt only.
        let mut hints: Vec<Vec<(String, &str)>> = Vec::new();
        if self.place == Place::Main {
            if let Some(go) = go {
                hints.push(vec![(up.clone(), " open · "), (go, " go to")]);
            }
            hints.push(vec![(up, " open")]);
        }
        let fits = hints.into_iter().find(|hint| {
            let width: usize = hint
                .iter()
                .map(|(key, action)| visible_width(key) + visible_width(action))
                .sum();
            used + 3 + width <= inner
        });
        if let Some(hint) = fits {
            let width: usize = hint
                .iter()
                .map(|(key, action)| visible_width(key) + visible_width(action))
                .sum();
            spans.push(Span::raw(" ".repeat(inner - used - width)));
            for (key, action) in hint {
                spans.push(Span::styled(key, st.text_style()));
                spans.push(Span::styled(action.to_string(), st.dim_style()));
            }
        }
        Line::from(spans)
    }

    /// The plan as one dim row at rest, and as its own rows in an open pane.
    fn plan_lines(&self, width: usize) -> Vec<Line<'static>> {
        let st = PaneStyle::current();
        if self.place != Place::Main {
            return Vec::new();
        }
        let Some((count, now)) = self.list.plan() else {
            return Vec::new();
        };
        let room = width.saturating_sub(visible_width(&count) + 7);
        let mut lines = vec![Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{count}  "), st.dim_style()),
            Span::styled(truncate_at_word(&now, room), st.text_style()),
        ])];
        if self.focused {
            lines.truncate(1);
            lines[0] = Line::from(vec![Span::raw("  "), Span::styled(count, st.dim_style())]);
            lines.extend(self.list.plan_items().into_iter().map(|(state, title)| {
                let item = Item {
                    id: 0,
                    number: None,
                    depth: 0,
                    state,
                    title: truncate_to_width(&title, width.saturating_sub(10), "…", false),
                    detail: Vec::new(),
                    secs: None,
                    fold: Fold::None,
                };
                plan_row(&item, &st)
            }));
        }
        lines
    }

    fn draw(&mut self, width: usize) -> Vec<String> {
        let st = PaneStyle::current();
        let open = self.focused;
        let cap = row_cap(self.screen_rows, open);
        let mut rows = self.rows(open);
        let more = rows.len().saturating_sub(cap);
        if !open {
            // No scrolling here: what still runs is never the part left out.
            drop_ended(&mut rows, more);
        }
        let picked = self.pick_in(&rows).filter(|_| open);
        self.selected = picked.map(|at| rows[at].id).or(self.selected);
        // The pane adds a 3-column gutter, and a row ends one column early.
        let inner = width.saturating_sub(4);
        let mut pane = Pane::new("");
        if open {
            pane = Pane::new("Tasks");
            pane.chip = Chip::Accent;
            let mut facts = Vec::new();
            if self.by_command {
                facts.push(Span::styled("/agents  ", st.text_style()));
            }
            facts.push(Span::styled(
                self.list.facts(self.place, self.reply_open),
                st.dim_style(),
            ));
            pane.facts = Line::from(facts);
            let hints = self.hints(picked.map(|at| &rows[at]));
            let refs: Vec<(&str, &str)> = hints.iter().map(|(k, a)| (k.as_str(), *a)).collect();
            pane.hint = fit_hint_line(&refs, false, width);
        } else {
            pane.top
                .push(self.rest_line(&rows, width.saturating_sub(2)));
        }
        pane.top.extend(self.plan_lines(width));
        pane.selected = picked;
        pane.rows = rows
            .iter()
            .enumerate()
            .map(|(at, item)| {
                if self.confirming == Some(item.id) {
                    let mut asked = item.clone();
                    let key = key_hint_text("app.panel.cancel");
                    asked.detail = vec![format!("press {key} again to stop it")];
                    asked.fold = Fold::None;
                    return row_line(&asked, inner, width, true);
                }
                row_line(item, inner, width, picked == Some(at))
            })
            .collect();
        pane.max_visible = Some(cap);
        if more > 0 {
            pane.bottom.push(Line::from(Span::styled(
                format!("  {more} more"),
                st.dim_style(),
            )));
        }
        pane.style = Some(st);
        pane.render(width)
    }
}

/// Drops up to `most` rows of work that ended, the last ones first.
fn drop_ended(rows: &mut Vec<Item>, most: usize) {
    for _ in 0..most {
        match rows.iter().rposition(|item| item.state.is_over()) {
            Some(at) => drop(rows.remove(at)),
            None => return,
        }
    }
}

/// A step of the plan: its dot and its words.
fn plan_row(item: &Item, st: &PaneStyle) -> Line<'static> {
    let mut line = row_line(item, usize::MAX / 2, usize::MAX / 2, false);
    // The title is the whole row: drop the columns that come after it.
    line.spans.truncate(5);
    if item.state == ItemState::Working {
        if let Some(title) = line.spans.last_mut() {
            title.style = st.text_style();
        }
    }
    let mut spans = vec![Span::raw("  ")];
    spans.append(&mut line.spans);
    Line::from(spans)
}

impl Component for TaskPanelComponent {
    fn render(&mut self, width: u16) -> Vec<String> {
        if self.disposed {
            return Vec::new();
        }
        if !self.is_drawn() {
            self.ticking = false;
            return Vec::new();
        }
        self.ticking = self.list.any_running();
        self.confirming = self
            .confirming
            .filter(|id| self.list.task(*id).is_some_and(can_stop));
        self.draw(usize::from(width))
    }

    fn handle_input(&mut self, data: &str) {
        if !is_key_release(data) {
            self.handle_key(data);
        }
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            self.confirming = None;
            self.unfolded = None;
            self.by_command = false;
        }
    }
}
