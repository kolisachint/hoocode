//! What the app-server needs beside its sessions: one process holds many of them, and the
//! subagents and the native helpers (the browser) of each must stay its own.
//!
//! - [`subagents`]: a session's subagents at every depth, for `turn/subagents/updated`.
//! - [`watch_subagents`]: says when to read them again.
//! - [`SessionsHost`]: the pool's native host. It hands a child the helper of the session that
//!   started it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use hoocode_app_server::{RunState, Subagent};
use hoocode_code_subagents::live_tree::ASKS;
use hoocode_code_subagents::pool::{HostFuture, NativeChildHost};
use hoocode_code_task_store::{task_store, Subscription, Task, TaskAgent, TaskSource, TaskStatus};

use crate::native_child::CliNativeHost;
use crate::native_tools::NativeHolder;

/// The shortest gap between two updates: a busy tree changes many times a second.
const TELL_EVERY: Duration = Duration::from_millis(250);

/// The subagents the session in `file` has started since `since_ms`, and theirs, oldest first.
pub(crate) fn subagents(file: &Path, since_ms: i64) -> Vec<Subagent> {
    let store = task_store();
    forest(&store.list(), &store.agents(), file, since_ms)
}

/// A row to look at: the run, its parent's id and depth, the thread's own call it belongs to.
type Open<'a> = (&'a Task, Option<(String, u32)>, Option<String>);

fn forest(tasks: &[Task], agents: &[TaskAgent], file: &Path, since_ms: i64) -> Vec<Subagent> {
    let runs: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.source == Some(TaskSource::Subagent) && t.agent.is_some())
        .collect();
    let since = u64::try_from(since_ms).unwrap_or(0);
    let mut found: Vec<(u64, Subagent)> = Vec::new();
    let mut open: Vec<Open> = runs
        .iter()
        .filter(|t| {
            t.reported_by.is_none() && t.session.as_deref() == Some(file) && t.created_at >= since
        })
        .map(|t| (*t, None, t.call.clone()))
        .collect();
    while let Some((task, parent, item)) = open.pop() {
        let Some(id) = task.agent.clone() else {
            continue;
        };
        let depth = parent.as_ref().map_or(1, |(_, depth)| depth + 1);
        for child in runs.iter().filter(|t| t.parent_task_id == Some(task.id)) {
            open.push((*child, Some((id.clone(), depth)), item.clone()));
        }
        let agent = agents.iter().find(|a| a.id == id);
        let activity = agent
            .and_then(|a| a.activity.clone())
            // "asks: …" stands on every agent a question passes through. The server knows which
            // one asks, and its request says what for.
            .filter(|a| task.status.is_active() && !a.is_empty() && !a.starts_with(ASKS));
        found.push((
            task.created_at,
            Subagent {
                parent_id: parent.map(|(id, _)| id),
                item_id: item,
                name: task
                    .subagent_mode
                    .clone()
                    .or_else(|| agent.map(|a| a.name.clone()))
                    .unwrap_or_default(),
                task: task.title.clone(),
                depth,
                state: state_of(task.status),
                activity,
                model: agent.and_then(|a| a.model.clone()),
                started_at_ms: ms(task.created_at),
                ended_at_ms: (!task.status.is_active()).then(|| ms(task.updated_at)),
                id,
            },
        ));
    }
    found.sort_by(|(a, x), (b, y)| (a, x.depth, &x.id).cmp(&(b, y.depth, &y.id)));
    found.into_iter().map(|(_, agent)| agent).collect()
}

fn state_of(status: TaskStatus) -> RunState {
    match status {
        TaskStatus::Pending => RunState::Todo,
        TaskStatus::InProgress => RunState::Running,
        TaskStatus::Done => RunState::Done,
        TaskStatus::Failed => RunState::Failed,
        TaskStatus::Cancelled => RunState::Stopped,
    }
}

fn ms(at: u64) -> i64 {
    i64::try_from(at).unwrap_or(i64::MAX)
}

/// Calls `changed` after the work in the task store changed, at most once every
/// [`TELL_EVERY`], until dropped.
pub(crate) fn watch_subagents(
    changed: impl Fn() + Send + 'static,
) -> std::io::Result<Subscription<'static>> {
    let (note, notes) = mpsc::channel::<()>();
    hoocode_runtime::spawn_named_thread("hoocode-agents-watch", move || {
        while notes.recv().is_ok() {
            changed();
            std::thread::sleep(TELL_EVERY);
            // What came meanwhile is one change.
            if notes.try_recv().is_ok() {
                while notes.try_recv().is_ok() {}
                changed();
            }
        }
    })?;
    Ok(task_store().subscribe(move || {
        let _ = note.send(());
    }))
}

// ---------------------------------------------------------------------------
// Native helpers

/// One session's native helpers and the host that hands them to its subagents.
struct SessionNative {
    holder: Arc<NativeHolder>,
    host: Arc<CliNativeHost>,
}

static SESSIONS: LazyLock<Mutex<HashMap<PathBuf, SessionNative>>> = LazyLock::new(Mutex::default);

fn sessions() -> MutexGuard<'static, HashMap<PathBuf, SessionNative>> {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps the helpers of the session in `file` until [`close_session`].
pub(crate) fn add_session(file: PathBuf, holder: Arc<NativeHolder>, host: Arc<CliNativeHost>) {
    let old = sessions().insert(file, SessionNative { holder, host });
    if let Some(old) = old {
        end_helpers(old.holder);
    }
}

/// The session in `file` is over: its browser closes, in the background.
pub(crate) fn close_session(file: &Path) {
    let gone = sessions().remove(file);
    if let Some(gone) = gone {
        end_helpers(gone.holder);
    }
}

fn end_helpers(holder: Arc<NativeHolder>) {
    hoocode_runtime::io_handle().spawn(async move { holder.shutdown().await });
}

/// The process ends: every session's helpers stop, before this returns.
pub(crate) async fn close_all_sessions() {
    let all: Vec<SessionNative> = sessions().drain().map(|(_, native)| native).collect();
    let ending: Vec<_> = all
        .into_iter()
        .map(|native| tokio::spawn(async move { native.holder.shutdown().await }))
        .collect();
    for end in ending {
        let _ = end.await;
    }
}

/// The pool's native host where one pool serves many sessions. A child belongs to the session
/// that started it, and gets that session's helper: one thread's subagent never sees another
/// thread's browser.
#[derive(Default)]
pub(crate) struct SessionsHost {
    /// Child task id → its session's host.
    children: Mutex<HashMap<String, Arc<CliNativeHost>>>,
}

impl SessionsHost {
    fn children(&self) -> MutexGuard<'_, HashMap<String, Arc<CliNativeHost>>> {
        self.children.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl NativeChildHost for SessionsHost {
    fn child_env(&self, task_id: &str, session: Option<&Path>) -> Option<Vec<(String, String)>> {
        let host = sessions().get(session?)?.host.clone();
        let env = host.child_env(task_id, session)?;
        self.children().insert(task_id.to_string(), host);
        Some(env)
    }

    fn ensure_helper<'a>(
        &'a self,
        task_id: &'a str,
        plugin: &'a str,
    ) -> HostFuture<'a, Result<(PathBuf, Option<PathBuf>), String>> {
        let host = self.children().get(task_id).cloned();
        Box::pin(async move {
            match host {
                Some(host) => host.ensure_helper(task_id, plugin).await,
                None => Err(format!("Unknown subagent {task_id}: no tier C identity.")),
            }
        })
    }

    fn child_ended<'a>(&'a self, task_id: &'a str) -> HostFuture<'a, ()> {
        let host = self.children().remove(task_id);
        Box::pin(async move {
            if let Some(host) = host {
                host.child_ended(task_id).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_code_task_store::{
        CreateTaskOptions, TaskAgentKind, TaskAgentPatch, TaskPatch, TaskStore,
    };

    fn run(
        store: &TaskStore,
        id: &str,
        name: &str,
        session: Option<&str>,
        parent: Option<u64>,
        activity: &str,
    ) -> u64 {
        let task = store.create(
            &format!("task of {id}"),
            CreateTaskOptions {
                source: Some(TaskSource::Subagent),
                subagent_mode: Some(name.into()),
                agent: Some(id.into()),
                session: session.map(PathBuf::from),
                parent_task_id: parent,
                reported_by: parent.map(|_| ("above".to_string(), 1)),
                call: Some(format!("call_{id}")),
                ..Default::default()
            },
        );
        store.update(
            task.id,
            TaskPatch {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        );
        store.upsert_agent(
            id,
            name,
            TaskAgentKind::Subagent,
            TaskAgentPatch {
                activity: Some(activity.into()),
                model: Some("m".into()),
                ..Default::default()
            },
        );
        task.id
    }

    fn of(store: &TaskStore, file: &str, since: i64) -> Vec<Subagent> {
        forest(&store.list(), &store.agents(), Path::new(file), since)
    }

    /// Three levels in one session, one in another: each session sees its own, with the depth,
    /// the parent and the thread's own call. A question that passes up is nobody's activity.
    #[test]
    fn a_session_sees_its_own_tree() {
        let store = TaskStore::new();
        let asks = "asks: run a command";
        let top = run(&store, "r1", "general-purpose", Some("/a"), None, asks);
        let middle = run(&store, "r2", "general-purpose", None, Some(top), asks);
        run(&store, "r3", "explore", None, Some(middle), asks);
        run(&store, "x1", "explore", Some("/b"), None, "thinking");

        let list = of(&store, "/a", 0);
        let row = |id: &str| list.iter().find(|a| a.id == id).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(
            [row("r1").depth, row("r2").depth, row("r3").depth],
            [1, 2, 3]
        );
        assert_eq!(row("r3").parent_id.as_deref(), Some("r2"));
        assert_eq!(row("r1").parent_id, None);
        assert!(list.iter().all(|a| a.item_id.as_deref() == Some("call_r1")));
        assert!(list
            .iter()
            .all(|a| a.state == RunState::Running && a.activity.is_none()));
        assert_eq!(row("r3").task, "task of r3");

        let other = of(&store, "/b", 0);
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].activity.as_deref(), Some("thinking"));
        assert_eq!(other[0].model.as_deref(), Some("m"));
    }

    #[test]
    fn an_ended_run_says_how_and_when_and_an_earlier_turns_runs_are_left_out() {
        let store = TaskStore::new();
        let id = run(&store, "r1", "explore", Some("/a"), None, "thinking");
        store.update(
            id,
            TaskPatch {
                status: Some(TaskStatus::Failed),
                ..Default::default()
            },
        );
        let list = of(&store, "/a", 0);
        assert_eq!(list[0].state, RunState::Failed);
        assert_eq!(list[0].activity, None);
        assert!(list[0].ended_at_ms.is_some());
        let later = list[0].started_at_ms + 1;
        assert!(of(&store, "/a", later).is_empty());
    }
}
