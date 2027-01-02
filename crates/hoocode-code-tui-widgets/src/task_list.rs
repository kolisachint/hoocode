//! What runs, as one list: the rows of the task pane, of the view inside an
//! agent and of the quit question.
//!
//! [`TaskList`] holds the store's tasks for one store version and answers
//! three questions: what belongs in a place ([`Place`]), how much of it runs
//! ([`Counts`]), and how a row reads ([`Item`], [`row_line`]). It has no state
//! of its own beside the store, so the pane and the quit question never
//! disagree about what is running.

use std::collections::HashMap;

use hoocode_code_agent_session::format::format_duration_secs;
use hoocode_code_subagents::live_tree::ASKS;
use hoocode_code_task_store::{
    job_name, now_ms, RowAction, Task, TaskAgent, TaskKind, TaskStatus, TaskStore,
};
use hoocode_tui_glyphs::status;
use hoocode_tui_ratatui::{Line, Palette, Span, Style};
use hoocode_tui_util::{truncate_at_word, visible_width};

use crate::pane::PaneStyle;

/// Below this width a row drops what an agent does now and keeps the count.
const NARROW: usize = 80;

/// Where the list is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Place {
    /// The main chat: what the person's own session started.
    #[default]
    Main,
    /// Inside the agent behind this task: what it started.
    Inside(u64),
}

/// A row's state, which its dot shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    /// It waits for the person.
    NeedsYou,
    Working,
    /// Queued, or due later.
    Waiting,
    Done,
    Failed,
    Stopped,
}

impl ItemState {
    pub fn is_over(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Stopped)
    }

    fn dot(self) -> (&'static str, Style) {
        let pal = Palette::current();
        match self {
            Self::NeedsYou => ("◌", pal.warn()),
            Self::Working => (status::RUNNING_STR, pal.acc()),
            Self::Waiting => (status::TODO_STR, pal.dim()),
            Self::Done => (status::DONE_STR, pal.dim()),
            Self::Failed => ("⊗", pal.err()),
            Self::Stopped => ("⊗", pal.dim()),
        }
    }
}

/// A state's dot and the space after it.
pub fn state_spans(state: ItemState) -> Vec<Span<'static>> {
    let (dot, style) = state.dot();
    vec![Span::styled(dot, style), Span::raw(" ")]
}

/// Whether a row has rows below it, and whether they show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    None,
    Closed,
    Open,
}

/// One row, ready to draw.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: u64,
    /// The key after `ctrl+x` that goes to it.
    pub number: Option<usize>,
    pub depth: usize,
    pub state: ItemState,
    pub title: String,
    /// What is done inside it, then what it does now.
    pub detail: Vec<String>,
    pub secs: Option<f64>,
    pub fold: Fold,
}

/// How much runs, at every level below a place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub agents: usize,
    pub pictures: usize,
    pub clips: usize,
    pub jobs: usize,
    pub sessions: usize,
    /// Rows that wait for the person.
    pub needs_you: usize,
    /// Work that has ended, with all it started. What ended inside an agent
    /// that still runs is in that agent's row (`2 of 6 done`) and not here.
    pub done: usize,
    pub failed: usize,
    pub stopped: usize,
}

impl Counts {
    /// Everything that runs on its own.
    pub fn running(&self) -> usize {
        self.stoppable() + self.jobs + self.sessions
    }

    /// What `ctrl+x x` stops: agents, pictures and clips.
    pub fn stoppable(&self) -> usize {
        self.agents + self.pictures + self.clips
    }

    /// `21 agents`, `1 agent and 2 pictures`: what `ctrl+x x` stops.
    pub fn stoppable_words(&self) -> String {
        join_words(&[
            (self.agents, "agent"),
            (self.pictures, "picture"),
            (self.clips, "clip"),
        ])
    }

    /// The same with the shell jobs: `21 agents and 2 shell jobs`.
    pub fn running_words(&self) -> String {
        join_words(&[
            (self.agents, "agent"),
            (self.pictures, "picture"),
            (self.clips, "clip"),
            (self.jobs, "shell job"),
            (self.sessions, "session"),
        ])
    }

    /// The facts after `Tasks`. Work that is over is named once the reply has
    /// ended: until then its rows say so.
    fn facts(&self, reply_open: bool) -> String {
        let mut parts = Vec::new();
        if self.needs_you > 0 {
            let verb = if self.needs_you == 1 { "needs" } else { "need" };
            parts.push(format!("{} {verb} you", self.needs_you));
        }
        let over = [
            (self.done, "done"),
            (self.failed, "failed"),
            (self.stopped, "stopped"),
        ];
        if over.iter().any(|(n, _)| *n > 0) && (!reply_open || self.running() == 0) {
            if self.running() > 0 {
                parts.push(format!("{} running", self.running()));
            }
            parts.extend(
                over.iter()
                    .filter(|(n, _)| *n > 0)
                    .map(|(n, word)| format!("{n} {word}")),
            );
        } else {
            let kinds = [
                (self.agents, "agent"),
                (self.pictures, "picture"),
                (self.clips, "clip"),
                (self.jobs, "shell job"),
                (self.sessions, "session"),
            ];
            parts.extend(
                kinds
                    .iter()
                    .filter(|(n, _)| *n > 0)
                    .map(|(n, word)| plural(*n, word)),
            );
        }
        parts.join(" · ")
    }
}

/// `1 agent`, `3 agents`.
pub fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn join_words(kinds: &[(usize, &str)]) -> String {
    let parts: Vec<String> = kinds
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, word)| plural(*n, word))
        .collect();
    match parts.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// What a list shows beside the running work.
#[derive(Debug, Clone, Default)]
pub struct Showing<'a> {
    pub place: Place,
    /// The reply goes on: work that ended during it stays in the list.
    pub reply_open: bool,
    /// The person opened the pane: everything that ended shows, and what
    /// needs no attention (timers, servers, the plan).
    pub open: bool,
    /// The one top row whose branch is open.
    pub unfolded: Option<u64>,
    /// What runs comes before what has ended (`/agents`).
    pub running_first: bool,
    /// The number of each row that has one.
    pub numbers: Option<&'a HashMap<u64, usize>>,
    /// The last line of a shell job's output, by row.
    pub job_lines: Option<&'a HashMap<u64, String>>,
}

/// The store's tasks at one version, with the tree between them.
#[derive(Debug, Default)]
pub struct TaskList {
    version: Option<u64>,
    tasks: Vec<Task>,
    agents: HashMap<String, TaskAgent>,
    index: HashMap<u64, usize>,
    children: HashMap<u64, Vec<u64>>,
    roots: Vec<u64>,
}

/// Work that runs on its own, which the counts cover.
fn is_work(kind: TaskKind) -> bool {
    matches!(
        kind,
        TaskKind::Subagent
            | TaskKind::Image
            | TaskKind::Video
            | TaskKind::Shell
            | TaskKind::Detached
    )
}

impl TaskList {
    /// Reads `store` again if it changed. The version is read before the copy,
    /// so a change that races it costs one more read and never a stale list.
    pub fn sync(&mut self, store: &TaskStore) -> bool {
        let version = store.version();
        if self.version == Some(version) {
            return false;
        }
        *self = Self::build(version, store.list(), store.agents());
        true
    }

    /// The list as `store` has it now.
    pub fn read(store: &TaskStore) -> Self {
        let mut list = Self::default();
        list.sync(store);
        list
    }

    fn build(version: u64, tasks: Vec<Task>, agents: Vec<TaskAgent>) -> Self {
        let index: HashMap<u64, usize> = tasks.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
        let mut children: HashMap<u64, Vec<u64>> = HashMap::new();
        let mut roots = Vec::new();
        for task in &tasks {
            match task
                .parent_task_id
                .filter(|parent| *parent != task.id && index.contains_key(parent))
            {
                Some(parent) => children.entry(parent).or_default().push(task.id),
                None if task.kind() != TaskKind::Plan => roots.push(task.id),
                None => {}
            }
        }
        Self {
            version: Some(version),
            agents: agents.into_iter().map(|a| (a.id.clone(), a)).collect(),
            tasks,
            index,
            children,
            roots,
        }
    }

    pub fn task(&self, id: u64) -> Option<&Task> {
        self.index.get(&id).map(|&i| &self.tasks[i])
    }

    /// The agent behind a task, if the store has one.
    pub fn agent_of(&self, task: &Task) -> Option<&TaskAgent> {
        self.agents.get(task.agent.as_ref()?)
    }

    /// The task of a run, by the run's id.
    pub fn task_of_run(&self, run_id: &str) -> Option<&Task> {
        self.tasks
            .iter()
            .find(|t| t.agent.as_deref() == Some(run_id))
    }

    /// The task of a row's producer key (a shell job's).
    pub fn task_of_key(&self, key: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.key.as_deref() == Some(key))
    }

    /// The tasks from the top one down to `id`, both included.
    pub fn path(&self, id: u64) -> Vec<&Task> {
        let mut path = Vec::new();
        let mut at = self.task(id);
        while let Some(task) = at {
            if path.len() > self.tasks.len() {
                break;
            }
            path.push(task);
            at = task.parent_task_id.and_then(|parent| self.task(parent));
        }
        path.reverse();
        path
    }

    /// The path's titles, as a person reads them.
    pub fn path_titles(&self, id: u64) -> Vec<String> {
        self.path(id).into_iter().map(title_of).collect()
    }

    fn children_of(&self, id: u64) -> &[u64] {
        self.children.get(&id).map_or(&[], Vec::as_slice)
    }

    /// The top rows of a place, in the order they were started.
    pub fn tops(&self, place: Place) -> &[u64] {
        match place {
            Place::Main => &self.roots,
            Place::Inside(id) => self.children_of(id),
        }
    }

    /// Every task below `id`, each level included.
    fn below(&self, id: u64) -> Vec<&Task> {
        let mut out = Vec::new();
        let mut open: Vec<u64> = self.children_of(id).to_vec();
        while let Some(id) = open.pop() {
            if out.len() > self.tasks.len() {
                break;
            }
            if let Some(task) = self.task(id) {
                out.push(task);
                open.extend(self.children_of(id));
            }
        }
        out
    }

    /// How much runs under a place, at every level.
    pub fn counts(&self, place: Place) -> Counts {
        let mut counts = Counts::default();
        for top in self.tops(place).iter().filter_map(|id| self.task(*id)) {
            let over = !top.status.is_active();
            let mut all = vec![top];
            all.extend(self.below(top.id));
            for task in all.into_iter().filter(|task| is_work(task.kind())) {
                match task.status {
                    TaskStatus::Done if over => counts.done += 1,
                    TaskStatus::Failed if over => counts.failed += 1,
                    TaskStatus::Cancelled if over => counts.stopped += 1,
                    TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled => {}
                    TaskStatus::Pending | TaskStatus::InProgress => match task.kind() {
                        TaskKind::Subagent => counts.agents += 1,
                        TaskKind::Image => counts.pictures += 1,
                        TaskKind::Video => counts.clips += 1,
                        TaskKind::Shell => counts.jobs += 1,
                        TaskKind::Detached => counts.sessions += 1,
                        TaskKind::Plan | TaskKind::Mcp | TaskKind::Schedule => {}
                    },
                }
            }
            counts.needs_you += usize::from(self.needs_you(top.id));
        }
        counts
    }

    /// Something in any place runs (drives the clock).
    pub fn any_running(&self) -> bool {
        self.tasks.iter().any(|task| {
            task.status == TaskStatus::InProgress && task.kind() != TaskKind::Plan
                || task.kind() == TaskKind::Schedule
        })
    }

    /// What an agent asks the person for (`asks: run a command`), if it does.
    fn ask_of(&self, task: &Task) -> Option<&str> {
        if !task.status.is_active() {
            return None;
        }
        self.agent_of(task)?
            .activity
            .as_deref()
            .filter(|activity| activity.starts_with(ASKS))
    }

    /// The ask of `id` or of anything below it.
    fn ask_under(&self, id: u64) -> Option<&str> {
        let own = self.task(id).and_then(|task| self.ask_of(task));
        own.or_else(|| {
            self.below(id)
                .into_iter()
                .find_map(|task| self.ask_of(task))
        })
    }

    /// Whether a row waits for the person: a sign-in, a session that parked its
    /// question, or a question of its own or of anything below it.
    fn needs_you(&self, id: u64) -> bool {
        self.task(id).is_some_and(|t| {
            t.action == Some(RowAction::Login)
                || (t.kind() == TaskKind::Detached && t.status == TaskStatus::Pending)
        }) || self.ask_under(id).is_some()
    }

    /// Whether a top row shows.
    fn shows(&self, task: &Task, showing: &Showing) -> bool {
        if self.needs_you(task.id) {
            return true;
        }
        if !is_work(task.kind()) {
            return showing.open && task.kind() != TaskKind::Plan;
        }
        let inside = matches!(showing.place, Place::Inside(_));
        task.status.is_active() || showing.open || showing.reply_open || inside
    }

    /// The rows of a place, top to bottom: what needs the person first, then
    /// each in the order it was started.
    pub fn items(&self, showing: &Showing) -> Vec<Item> {
        let mut tops: Vec<&Task> = self
            .tops(showing.place)
            .iter()
            .filter_map(|id| self.task(*id))
            .filter(|task| self.shows(task, showing))
            .collect();
        tops.sort_by_key(|task| {
            let over = showing.running_first && is_work(task.kind()) && !task.status.is_active();
            (!self.needs_you(task.id), over)
        });
        let mut items = Vec::new();
        for task in tops {
            self.add_items(task, 0, showing, &mut items);
        }
        items
    }

    fn add_items(&self, task: &Task, depth: usize, showing: &Showing, items: &mut Vec<Item>) {
        let inside: Vec<&Task> = self
            .children_of(task.id)
            .iter()
            .filter_map(|id| self.task(*id))
            .filter(|task| is_work(task.kind()))
            .collect();
        // Only an open pane unfolds a branch, and then the whole of it.
        let unfolded = showing.open && (depth > 0 || showing.unfolded == Some(task.id));
        items.push(Item {
            id: task.id,
            number: showing
                .numbers
                .filter(|_| depth == 0)
                .and_then(|numbers| numbers.get(&task.id).copied()),
            depth,
            state: self.state_of(task),
            title: title_of(task),
            detail: self.detail_of(task, unfolded, showing),
            secs: secs_of(task),
            fold: match (inside.is_empty() || !showing.open, unfolded) {
                (true, _) => Fold::None,
                (false, true) => Fold::Open,
                (false, false) => Fold::Closed,
            },
        });
        if unfolded {
            for child in inside {
                self.add_items(child, depth + 1, showing, items);
            }
        }
    }

    /// A task's state and what it says, for the view inside it:
    /// `1 of 2 done · 36s`, `working · 31s`, `done · 9s`.
    pub fn standing(&self, id: u64) -> Option<(ItemState, String)> {
        let task = self.task(id)?;
        let state = self.state_of(task);
        let detail = match state {
            ItemState::Working if task.kind() == TaskKind::Shell => "running".to_string(),
            ItemState::Working => {
                let over = self.detail_of(task, true, &Showing::default());
                let inside = self.below(id).iter().any(|t| is_work(t.kind()));
                if inside {
                    over.concat()
                } else {
                    "working".to_string()
                }
            }
            _ => self.detail_of(task, true, &Showing::default()).join(" · "),
        };
        let time = secs_of(task).map(short_time);
        Some((
            state,
            [Some(detail), time]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
        ))
    }

    /// The bottom line while the view is inside a task.
    pub fn standing_line(&self, id: u64) -> Option<(ItemState, String)> {
        let task = self.task(id)?;
        let state = self.state_of(task);
        let what = match task.kind() {
            TaskKind::Shell => "this job",
            _ => "this agent",
        };
        let under = self.counts(Place::Inside(id));
        let words = match state {
            ItemState::NeedsYou => "waits for you".to_string(),
            ItemState::Waiting => "is queued".to_string(),
            ItemState::Done => "is done".to_string(),
            ItemState::Failed => "failed".to_string(),
            ItemState::Stopped => "was stopped".to_string(),
            ItemState::Working if task.kind() == TaskKind::Shell => "is running".to_string(),
            ItemState::Working if under.running() > 0 => {
                format!("waits for {}", under.running_words())
            }
            ItemState::Working => "is working".to_string(),
        };
        let time = secs_of(task).map(short_time);
        let words = format!("{what} {words}");
        Some((
            state,
            match time {
                Some(time) => format!("{words} · {time}"),
                None => words,
            },
        ))
    }

    /// Everything that runs, one row for each thing the person started, with
    /// what a quit does to it.
    pub fn quit_items(&self) -> Vec<Item> {
        let mut items = self.items(&Showing::default());
        items.retain(|item| {
            self.task(item.id)
                .is_some_and(|task| is_work(task.kind()) && task.status.is_active())
        });
        for item in &mut items {
            let Some(task) = self.task(item.id) else {
                continue;
            };
            let under = self.counts(Place::Inside(item.id)).running();
            item.fold = Fold::None;
            item.state = ItemState::Working;
            item.detail = vec![match task.kind() {
                TaskKind::Shell | TaskKind::Detached => "can keep running".to_string(),
                _ if under > 0 => format!("{}, will stop", plural(under + 1, "agent")),
                _ => "will stop".to_string(),
            }];
        }
        items
    }

    fn state_of(&self, task: &Task) -> ItemState {
        if self.needs_you(task.id) {
            return ItemState::NeedsYou;
        }
        match task.status {
            TaskStatus::Pending => ItemState::Waiting,
            // A server that is up is not work.
            TaskStatus::InProgress if is_work(task.kind()) => ItemState::Working,
            TaskStatus::InProgress if task.kind() == TaskKind::Schedule => ItemState::Working,
            TaskStatus::InProgress => ItemState::Waiting,
            TaskStatus::Done => ItemState::Done,
            TaskStatus::Failed => ItemState::Failed,
            TaskStatus::Cancelled => ItemState::Stopped,
        }
    }

    /// What is done inside a row, then what it does now.
    fn detail_of(&self, task: &Task, unfolded: bool, showing: &Showing) -> Vec<String> {
        if task.action == Some(RowAction::Login) {
            return vec!["sign in to use it".into()];
        }
        if let Some(ask) = self.ask_under(task.id) {
            return vec![ask.to_string()];
        }
        let below: Vec<&Task> = self
            .below(task.id)
            .into_iter()
            .filter(|t| is_work(t.kind()))
            .collect();
        let over = below.iter().filter(|t| !t.status.is_active()).count();
        match task.status {
            TaskStatus::Done => match task.kind() {
                TaskKind::Subagent if !below.is_empty() => {
                    vec!["done".into(), plural(below.len() + 1, "agent").to_string()]
                }
                _ => vec!["done".into()],
            },
            TaskStatus::Cancelled => vec!["stopped".into()],
            TaskStatus::Failed => {
                let why = task
                    .note
                    .clone()
                    .or_else(|| self.agent_of(task).and_then(|a| a.cause.clone()))
                    .map(|why| why.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|why| !why.is_empty());
                // The dot says that it failed; the words say why.
                vec![why.unwrap_or_else(|| "failed".into())]
            }
            TaskStatus::Pending | TaskStatus::InProgress => match task.kind() {
                TaskKind::Subagent if task.status == TaskStatus::Pending => vec!["queued".into()],
                TaskKind::Subagent if !below.is_empty() => {
                    let mut detail = vec![format!("{over} of {} done", below.len())];
                    if !unfolded {
                        detail.extend(self.newest_activity(&below));
                    }
                    detail
                }
                TaskKind::Subagent => {
                    let now = self
                        .agent_of(task)
                        .and_then(|a| a.activity.clone())
                        .filter(|a| !a.is_empty());
                    let mut detail = vec![now.unwrap_or_else(|| "starting".into())];
                    // A cue such as the model it had to move to.
                    detail.extend(task.note.clone().filter(|note| !note.is_empty()));
                    detail
                }
                TaskKind::Shell => {
                    let line = showing.job_lines.and_then(|lines| lines.get(&task.id));
                    vec![line.cloned().unwrap_or_else(|| "no output yet".into())]
                }
                TaskKind::Image => vec!["making it".into()],
                TaskKind::Video => vec!["making it".into()],
                TaskKind::Schedule if task.status == TaskStatus::InProgress => {
                    vec!["running".into()]
                }
                TaskKind::Schedule => vec![next_run(task).unwrap_or_else(|| "waiting".into())],
                TaskKind::Detached => {
                    let mut detail = vec![task.note.clone().unwrap_or_default()];
                    if let Some(path) = &task.log_path {
                        detail.push(format!("hoocode --session {}", path.display()));
                    }
                    detail
                }
                _ => vec![task.note.clone().unwrap_or_default()],
            },
        }
    }

    /// What was started most recently among `below`, in words.
    fn newest_activity(&self, below: &[&Task]) -> Option<String> {
        below
            .iter()
            .filter(|task| task.status.is_active())
            .filter_map(|task| self.agent_of(task))
            .filter(|agent| agent.activity.as_ref().is_some_and(|a| !a.is_empty()))
            .max_by_key(|agent| agent.activity_at)
            .and_then(|agent| agent.activity.clone())
    }

    /// The facts of the pane's first line.
    pub fn facts(&self, place: Place, reply_open: bool) -> String {
        self.counts(place).facts(reply_open)
    }

    /// The plan's row: `plan 1/3  Find why the total is wrong`, while it is open.
    pub fn plan(&self) -> Option<(String, String)> {
        let items: Vec<&Task> = self.tasks.iter().filter(|t| t.is_plan_item()).collect();
        let done = items
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .count();
        let now = items
            .iter()
            .find(|t| t.status == TaskStatus::InProgress)
            .or_else(|| items.iter().find(|t| t.status == TaskStatus::Pending))?;
        Some((format!("plan {done}/{}", items.len()), now.title.clone()))
    }

    /// The plan's own rows, for an open pane.
    pub fn plan_items(&self) -> Vec<(ItemState, String)> {
        self.tasks
            .iter()
            .filter(|t| t.is_plan_item())
            .map(|t| {
                let state = match t.status {
                    TaskStatus::InProgress => ItemState::Working,
                    TaskStatus::Done => ItemState::Done,
                    TaskStatus::Failed => ItemState::Failed,
                    TaskStatus::Cancelled => ItemState::Stopped,
                    TaskStatus::Pending => ItemState::Waiting,
                };
                (state, t.title.clone())
            })
            .collect()
    }
}

/// A row's title: a shell job by what it runs, anything else as it was named.
pub fn title_of(task: &Task) -> String {
    match task.kind() {
        TaskKind::Shell => job_name(&task.title),
        _ => task.title.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// How long a row's work has run, or ran.
fn secs_of(task: &Task) -> Option<f64> {
    if !is_work(task.kind()) || task.status == TaskStatus::Pending {
        return None;
    }
    let end = if task.status.is_active() {
        now_ms()
    } else {
        task.updated_at
    };
    Some(end.saturating_sub(task.created_at) as f64 / 1000.0)
}

/// `in 4m` for a timer that waits for its next run.
fn next_run(task: &Task) -> Option<String> {
    let now = now_ms();
    let next = task.next_at.filter(|next| *next > now)?;
    Some(format!(
        "next in {}",
        format_duration_secs(((next - now) / 1000) as f64)
    ))
}

/// `41s`, `1m46s`: a time that fits at a row's end.
pub fn short_time(secs: f64) -> String {
    let secs = secs.max(0.0) as u64;
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

/// Where the details start, from the row's own left edge (after the gutter).
fn detail_column(width: usize) -> usize {
    if width < NARROW {
        30
    } else {
        41
    }
}

/// One row, `inner` columns wide, of a list drawn `width` columns wide:
/// number, dot, title, then the detail in its own column and the time at the
/// right. A title is cut before its details are.
pub fn row_line(item: &Item, inner: usize, width: usize, selected: bool) -> Line<'static> {
    let st = PaneStyle::current();
    let (dot, dot_style) = item.state.dot();
    let number = match item.number.filter(|n| *n <= 9) {
        Some(n) => format!("{n} "),
        None => "  ".into(),
    };
    let time = item.secs.map(short_time).unwrap_or_default();
    let time_width = if time.is_empty() {
        0
    } else {
        visible_width(&time) + 1
    };
    let column = detail_column(width).min(inner.saturating_sub(time_width));
    let indent = "  ".repeat(item.depth);
    let left = visible_width(&number) + visible_width(&indent) + 2;
    let title = truncate_at_word(&item.title, column.saturating_sub(left + 2).max(8));
    let title_style = if item.state.is_over() {
        st.dim_style()
    } else if selected {
        st.text_style()
            .add_modifier(hoocode_tui_ratatui::Modifier::BOLD)
    } else {
        st.text_style()
    };
    let used = left + visible_width(&title);
    let gap = column.saturating_sub(used).max(2);
    let fold = match item.fold {
        Fold::Closed => " ▸",
        _ => "",
    };
    let room = inner.saturating_sub(used + gap + time_width + visible_width(fold) + 1);
    let detail = fit_detail(&item.detail, room, width);
    let detail_style = if item.state == ItemState::NeedsYou {
        Palette::current().warn()
    } else if item.state == ItemState::Failed {
        Palette::current().err()
    } else {
        st.dim_style()
    };
    let shown = visible_width(&detail) + visible_width(fold);
    let pad = inner.saturating_sub(used + gap + shown + visible_width(&time));
    let mut spans = vec![
        Span::styled(number, st.dim_style()),
        Span::raw(indent),
        Span::styled(dot.to_string(), dot_style),
        Span::raw(" "),
        Span::styled(title, title_style),
        Span::raw(" ".repeat(gap)),
        Span::styled(detail, detail_style),
        Span::styled(fold.to_string(), st.dim_style()),
    ];
    if !time.is_empty() {
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(time, st.dim_style()));
    }
    Line::from(spans)
}

/// The parts that fit: the first always, the rest from left to right.
fn fit_detail(parts: &[String], room: usize, width: usize) -> String {
    let mut out = String::new();
    for (i, part) in parts.iter().filter(|p| !p.is_empty()).enumerate() {
        if i > 0 && width < NARROW {
            break;
        }
        let next = if out.is_empty() {
            part.clone()
        } else {
            format!("{out} · {part}")
        };
        if visible_width(&next) > room {
            let cut = truncate_at_word(&next, room);
            // A second part that only shows its first letters says nothing.
            if out.is_empty() || visible_width(&cut) > visible_width(&out) + 8 {
                return cut;
            }
            break;
        }
        out = next;
    }
    out
}
