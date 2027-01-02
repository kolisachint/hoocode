//! The work a subagent started itself, drawn by its parent while it runs.
//!
//! A subagent is a process with a task store of its own. Whenever that store
//! changes it writes one `task_tree` line with all of its work: the agents,
//! pictures, videos and shell jobs it started, each with the same below it.
//! The parent keeps those rows under the run's own row ([`place`]), so its
//! store holds every level, and a run's report to *its* parent carries every
//! level below it.
//!
//! Each line carries the whole tree. A row is made once ([`Task::reported_by`]
//! says which run reports it, and its id there) and is only written again when
//! something in it changed, so a finished row keeps its end time.

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use hoocode_code_task_store::{
    job_name, task_store, CreateTaskOptions, Task, TaskAgent, TaskAgentKind, TaskAgentPatch,
    TaskAgentState, TaskPatch, TaskSource, TaskStatus, TaskStore,
};
use serde_json::{json, Value};

use crate::result::{build_task_forest, RunFacts, SubagentTaskNode};
use crate::tools::{parse_status, usage_of};

/// The event a child reports its tree with.
pub const EVENT: &str = "task_tree";

/// How an agent's activity starts while a call of its own waits for the person.
pub const ASKS: &str = "asks: ";

/// What the person is asked for, for the row of the agent that asks.
pub fn ask_words(tool: &str) -> String {
    let what = match tool {
        "Shell" => "run a command",
        "Edit" | "Write" => "change a file",
        "WebFetch" => "open a page",
        "WebSearch" => "search the web",
        "Image" => "make a picture",
        "Video" => "make a clip",
        "BrowserAct" | "BrowserNav" | "BrowserTabs" => "use a web page",
        "BrowserEval" => "run a script in a web page",
        _ => return format!("{ASKS}use {tool}"),
    };
    format!("{ASKS}{what}")
}

/// The shortest gap between two reports of one child.
const REPORT_EVERY: Duration = Duration::from_millis(200);

/// The work a parent draws: what runs on its own, not a plan or a server's state.
fn is_work(source: Option<TaskSource>) -> bool {
    matches!(
        source,
        Some(TaskSource::Subagent | TaskSource::Image | TaskSource::Video | TaskSource::Shell)
    )
}

/// This process's work as a forest, each run with its id, model and activity.
pub fn work_forest(tasks: &[Task], agents: &[TaskAgent]) -> Vec<SubagentTaskNode> {
    let work: Vec<Task> = tasks
        .iter()
        .filter(|task| is_work(task.source))
        .cloned()
        .collect();
    let started: HashMap<u64, u64> = work.iter().map(|t| (t.id, t.created_at)).collect();
    let runs: HashMap<u64, String> = work
        .iter()
        .filter_map(|t| t.agent.clone().map(|run| (t.id, run)))
        .collect();
    let mut forest = build_task_forest(&work);
    add_facts(&mut forest, &started, &runs, agents);
    forest
}

fn add_facts(
    nodes: &mut [SubagentTaskNode],
    started: &HashMap<u64, u64>,
    runs: &HashMap<u64, String>,
    agents: &[TaskAgent],
) {
    for node in nodes {
        node.started_at = started.get(&node.id).copied();
        node.run = runs.get(&node.id).map(|run| {
            let agent = agents.iter().find(|a| a.id == *run);
            RunFacts {
                id: run.clone(),
                name: agent.map(|a| a.name.clone()).unwrap_or_default(),
                model: agent.and_then(|a| a.model.clone()),
                activity: agent.and_then(|a| a.activity.clone()),
                activity_at: agent.and_then(|a| a.activity_at),
            }
        });
        add_facts(&mut node.children, started, runs, agents);
    }
}

/// The `task_tree` line for what the store holds now.
fn report(store: &TaskStore) -> Value {
    let tree: Vec<Value> = work_forest(&store.list(), &store.agents())
        .iter()
        .map(SubagentTaskNode::to_json)
        .collect();
    json!({"type": EVENT, "tree": tree})
}

/// Reports this process's work to `send` whenever it changes, until dropped.
/// For a subagent child; the parent reads the lines with [`place`].
pub struct TreeReporter {
    _changes: hoocode_code_task_store::Subscription<'static>,
}

impl TreeReporter {
    pub fn start(send: impl Fn(Value) -> bool + Send + 'static) -> Self {
        let (changed, changes) = mpsc::channel::<()>();
        // Without the thread the parent shows this run without its tree.
        let _ = hoocode_runtime::spawn_named_thread("hoocode-live-tree", move || {
            report_changes(&changes, &send)
        });
        Self {
            _changes: task_store().subscribe(move || {
                let _ = changed.send(());
            }),
        }
    }
}

fn report_changes(changes: &mpsc::Receiver<()>, send: &dyn Fn(Value) -> bool) {
    let mut last = json!({"type": EVENT, "tree": []});
    while changes.recv().is_ok() {
        let now = report(task_store());
        if now != last {
            last = now.clone();
            if !send(now) {
                return;
            }
        }
        // Everything that changes meanwhile goes in one line.
        std::thread::sleep(REPORT_EVERY);
        let mut more = false;
        loop {
            match changes.recv_timeout(Duration::ZERO) {
                Ok(()) => more = true,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if more {
            let now = report(task_store());
            if now != last {
                last = now.clone();
                if !send(now) {
                    return;
                }
            }
        }
    }
}

/// Draws `run_id`'s own work below its row. Work of an unknown run is dropped.
pub fn place(run_id: &str, nodes: Option<&Value>) {
    place_in(task_store(), run_id, nodes);
}

fn place_in(store: &TaskStore, run_id: &str, nodes: Option<&Value>) {
    let tasks = store.list();
    let Some(owner) = tasks.iter().find(|t| t.agent.as_deref() == Some(run_id)) else {
        return;
    };
    let rows: HashMap<u64, Task> = tasks
        .iter()
        .filter_map(|task| match &task.reported_by {
            Some((run, id)) if run == run_id => Some((*id, task.clone())),
            _ => None,
        })
        .collect();
    let parent = owner.id;
    store.batch(|store| place_nodes(store, &rows, run_id, nodes, parent));
}

fn place_nodes(
    store: &TaskStore,
    rows: &HashMap<u64, Task>,
    run_id: &str,
    nodes: Option<&Value>,
    parent: u64,
) {
    let text = |node: &Value, key: &str| node.get(key).and_then(Value::as_str).map(String::from);
    for node in nodes.and_then(Value::as_array).into_iter().flatten() {
        let source = text(node, "source").and_then(|s| source_of(&s));
        let Some(id) = node.get("id").and_then(Value::as_u64) else {
            continue;
        };
        if !is_work(source) {
            continue;
        }
        let run = node.get("run").and_then(RunFacts::from_json);
        let status = text(node, "status").and_then(|s| parse_status(&s));
        let usage = usage_of(node.get("usage"));
        let row = match rows.get(&id) {
            Some(row) => row.clone(),
            None => store.create(
                &text(node, "title").unwrap_or_default(),
                CreateTaskOptions {
                    source,
                    subagent_mode: text(node, "subagentMode"),
                    agent: run.as_ref().map(|run| run.id.clone()),
                    parent_task_id: Some(parent),
                    reported_by: Some((run_id.to_string(), id)),
                    started_at: node.get("startedAt").and_then(Value::as_u64),
                    call: text(node, "call"),
                    ..Default::default()
                },
            ),
        };
        if status.is_some_and(|status| status != row.status) || usage != row.usage {
            store.update(
                row.id,
                TaskPatch {
                    status,
                    usage,
                    ..Default::default()
                },
            );
        }
        if let Some(run) = run {
            place_run(store, &run, status.unwrap_or(row.status));
        }
        place_nodes(store, rows, run_id, node.get("children"), row.id);
    }
}

/// The roster row behind a reported agent: its name, model and activity.
fn place_run(store: &TaskStore, run: &RunFacts, status: TaskStatus) {
    let state = match status {
        TaskStatus::Pending => TaskAgentState::Queued,
        TaskStatus::InProgress => TaskAgentState::Running,
        TaskStatus::Done => TaskAgentState::Done,
        TaskStatus::Failed => TaskAgentState::Failed,
        TaskStatus::Cancelled => TaskAgentState::Cancelled,
    };
    let activity = Some(run.activity.clone().unwrap_or_default());
    let known = store.agents().into_iter().find(|a| a.id == run.id);
    let same = known.is_some_and(|a| {
        a.state == Some(state)
            && a.model == run.model
            && a.activity.clone().unwrap_or_default() == activity.clone().unwrap_or_default()
    });
    if !same {
        store.upsert_agent(
            &run.id,
            &run.name,
            TaskAgentKind::Subagent,
            TaskAgentPatch {
                role: Some("subagent".into()),
                state: Some(state),
                model: run.model.clone(),
                activity,
                activity_at: run.activity_at,
                ..Default::default()
            },
        );
    }
}

/// A run ended: whatever it started and did not report as ended went with it.
pub fn close(run_id: &str) {
    close_in(task_store(), run_id);
}

fn close_in(store: &TaskStore, run_id: &str) {
    let open: Vec<Task> = store
        .list()
        .into_iter()
        .filter(|task| {
            task.status.is_active()
                && task
                    .reported_by
                    .as_ref()
                    .is_some_and(|(run, _)| run == run_id)
        })
        .collect();
    store.batch(|store| {
        for task in open {
            store.update(
                task.id,
                TaskPatch {
                    status: Some(TaskStatus::Cancelled),
                    ..Default::default()
                },
            );
            if let Some(run) = &task.agent {
                store.patch_agent(
                    run,
                    TaskAgentPatch {
                        state: Some(TaskAgentState::Cancelled),
                        activity: Some(String::new()),
                        ..Default::default()
                    },
                );
            }
        }
    });
}

fn source_of(name: &str) -> Option<TaskSource> {
    Some(match name {
        "subagent" => TaskSource::Subagent,
        "image" => TaskSource::Image,
        "video" => TaskSource::Video,
        "shell" => TaskSource::Shell,
        "mcp" => TaskSource::Mcp,
        "schedule" => TaskSource::Schedule,
        "detached" => TaskSource::Detached,
        _ => return None,
    })
}

/// What an agent does now, for its row: `reading src/cart.js`, `running npm test`.
pub fn activity_words(tool: &str, subject: &str) -> String {
    let subject = subject.trim();
    let verb = match tool {
        "Read" => "reading",
        "Edit" | "Write" => "editing",
        "Grep" | "Glob" | "WebSearch" => "searching",
        "WebFetch" | "BrowserOpen" => "opening",
        "BrowserSnapshot" | "BrowserScreenshot" => "looking at a web page",
        "BrowserAct" | "BrowserNav" | "BrowserTabs" => "using a web page",
        "BrowserWait" => "waiting for a web page",
        "BrowserEval" => "running a script in a web page",
        "Shell" => {
            return format!("running {}", job_name(subject))
                .trim_end()
                .to_string()
        }
        "Agent" => "starting an agent",
        "AgentOutput" => "waiting for its agents",
        "Image" => "making a picture",
        "Video" => "making a clip",
        _ => return format!("{tool} {subject}").trim_end().to_string(),
    };
    if subject.is_empty() || verb.contains(' ') {
        verb.to_string()
    } else {
        format!("{verb} {subject}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(store: &TaskStore, title: &str, run_id: &str) -> u64 {
        let id = store
            .create(
                title,
                CreateTaskOptions {
                    source: Some(TaskSource::Subagent),
                    agent: Some(run_id.into()),
                    ..Default::default()
                },
            )
            .id;
        store.upsert_agent(
            run_id,
            title,
            TaskAgentKind::Subagent,
            TaskAgentPatch {
                state: Some(TaskAgentState::Running),
                activity: Some("reading a.rs".into()),
                ..Default::default()
            },
        );
        store.update(
            id,
            TaskPatch {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        );
        id
    }

    fn tree_of(store: &TaskStore) -> Value {
        report(store)["tree"].clone()
    }

    /// Three processes, each with its own store: what the deepest one started
    /// shows in the top one, under the right row.
    #[test]
    fn every_level_reaches_the_top() {
        let (top, middle, deep) = (TaskStore::new(), TaskStore::new(), TaskStore::new());
        run(&top, "review the cart", "r1");
        run(&middle, "review cart.js", "r2");
        run(&deep, "run the check", "r3");
        place_in(&middle, "r2", Some(&tree_of(&deep)));
        place_in(&top, "r1", Some(&tree_of(&middle)));

        let rows = top.list();
        let row = |title: &str| rows.iter().find(|t| t.title == title).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            row("run the check").parent_task_id,
            Some(row("review cart.js").id)
        );
        assert_eq!(row("run the check").agent.as_deref(), Some("r3"));
        let agents = top.agents();
        let deepest = agents.iter().find(|a| a.id == "r3").unwrap();
        assert_eq!(deepest.activity.as_deref(), Some("reading a.rs"));
    }

    /// The same tree again makes no row and moves no clock.
    #[test]
    fn a_repeated_report_changes_nothing() {
        let (top, child) = (TaskStore::new(), TaskStore::new());
        run(&top, "review", "r1");
        run(&child, "look", "r2");
        place_in(&top, "r1", Some(&tree_of(&child)));
        let (rows, agents) = (top.list(), top.agents());
        place_in(&top, "r1", Some(&tree_of(&child)));
        assert_eq!(top.list(), rows);
        assert_eq!(top.agents(), agents);
    }

    /// A run that ends takes the work it never reported as ended with it, and
    /// leaves what did end as it was.
    #[test]
    fn an_ended_run_closes_its_open_rows() {
        let (top, child) = (TaskStore::new(), TaskStore::new());
        run(&top, "review", "r1");
        let done = run(&child, "done one", "r2");
        run(&child, "open one", "r3");
        child.update(
            done,
            TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        );
        place_in(&top, "r1", Some(&tree_of(&child)));
        close_in(&top, "r1");
        let status = |title: &str| top.list().iter().find(|t| t.title == title).unwrap().status;
        assert_eq!(status("done one"), TaskStatus::Done);
        assert_eq!(status("open one"), TaskStatus::Cancelled);
        assert_eq!(status("review"), TaskStatus::InProgress);
    }

    #[test]
    fn plans_and_servers_are_not_reported() {
        let child = TaskStore::new();
        child.create("a todo", CreateTaskOptions::default());
        child.create(
            "linear",
            CreateTaskOptions {
                source: Some(TaskSource::Mcp),
                ..Default::default()
            },
        );
        assert_eq!(tree_of(&child), json!([]));
    }

    #[test]
    fn an_activity_reads_as_words() {
        assert_eq!(activity_words("Read", " src/a.rs"), "reading src/a.rs");
        assert_eq!(activity_words("Shell", "npm test"), "running npm test");
        assert_eq!(activity_words("Agent", "x"), "starting an agent");
        assert_eq!(activity_words("linear_search", ""), "linear_search");
        assert_eq!(activity_words("echo mcp:x", "hi"), "echo mcp:x hi");
        assert_eq!(activity_words("BrowserAct", "click e4"), "using a web page");
    }
}
