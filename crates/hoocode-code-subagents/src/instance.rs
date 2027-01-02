//! `core/subagent-pool-instance.ts`: the process-wide [`SubagentPool`].
//!
//! The Agent tool and `/subagent` share one pool, so concurrency limits,
//! lifeguard monitoring and token budgets span every delegation in the
//! session. Created lazily on first use (inside a tokio runtime).

use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Instant;

use hoocode_ai_types::Model;
use hoocode_code_models::{resolve_scoped_models, ResolvedScoped};
use hoocode_code_permissions::ClearanceRelay;
use hoocode_code_settings::{deep_merge_settings, ScopedModel, SettingsManager};
use hoocode_code_task_store::{task_store, TaskAgentPatch};
use serde_json::Value;

use crate::depth::{pool_concurrency_for_depth, ProcessEnv};
use crate::limits::SubagentLimitSettings;
use crate::live::{LiveForwarder, LiveSink};
use crate::live_tree;
use crate::model_categories::CategorySettings;
use crate::pool::{SubagentPool, SubagentPoolOptions};

#[derive(Default)]
struct Instance {
    pool: Option<SubagentPool>,
    override_pool: Option<SubagentPool>,
    /// Latest non-default skill paths, kept in sync with the resource loader.
    skill_paths: Vec<String>,
    /// The session's scoped models (`--models`), replacing `scopedModels` from
    /// the settings for this run. `None`: read the settings.
    scoped_override: Option<Vec<ScopedModel>>,
}

static INSTANCE: LazyLock<Mutex<Instance>> = LazyLock::new(Mutex::default);

/// Where the UI receives live run events (set by the TUI; `None` elsewhere).
static LIVE_SINK: LazyLock<Mutex<Option<LiveSink>>> = LazyLock::new(Mutex::default);

/// Who decides the gated calls subagents ask about: the TUI's card, the gate of
/// a headless json or print run, or, in a subagent that has subagents of its
/// own, its parent (`None` elsewhere, and then every such call is denied).
static CLEARANCE_RELAY: LazyLock<Mutex<Option<Arc<dyn ClearanceRelay>>>> =
    LazyLock::new(Mutex::default);

/// The session's tier C native host (see [`crate::pool::NativeChildHost`]):
/// mints child identities, ensures helper sockets and deregisters ended
/// children. Set when the session is assembled; applies to the shared pools
/// too, if they exist.
static NATIVE_HOST: LazyLock<Mutex<Option<Arc<dyn crate::pool::NativeChildHost>>>> =
    LazyLock::new(Mutex::default);

fn instance() -> MutexGuard<'static, Instance> {
    INSTANCE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sets (or clears) where live run events go. Read at each event, so it may be
/// set before or after the pool exists.
pub fn set_live_sink(sink: Option<LiveSink>) {
    *LIVE_SINK.lock().unwrap_or_else(|e| e.into_inner()) = sink;
}

/// Sets (or clears) who decides the gated calls subagents ask about. Applies to
/// the shared pool too, if it exists.
pub fn set_clearance_relay(relay: Option<Arc<dyn ClearanceRelay>>) {
    *CLEARANCE_RELAY.lock().unwrap_or_else(|e| e.into_inner()) = relay.clone();
    if let Some(pool) = &instance().pool {
        pool.set_clearance_relay(relay);
    }
}

/// Sets (or clears) the session's tier C native host. Applies to the shared
/// pools too, if they exist.
pub fn set_native_child_host(host: Option<Arc<dyn crate::pool::NativeChildHost>>) {
    *NATIVE_HOST.lock().unwrap_or_else(|e| e.into_inner()) = host.clone();
    if let Some(pool) = &instance().pool {
        pool.set_native_host(host);
    }
}

/// The host set by [`set_native_child_host`], if any.
pub fn native_child_host() -> Option<Arc<dyn crate::pool::NativeChildHost>> {
    NATIVE_HOST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// The relay set by [`set_clearance_relay`], if any.
pub fn clearance_relay() -> Option<Arc<dyn ClearanceRelay>> {
    CLEARANCE_RELAY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// `getSubagentSpawnCommand`: this executable, no prefix args.
fn spawn_command() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_else(|_| "hoocode".into())
}

/// Whether the process-wide pool is running or has queued this task.
pub fn pool_has_live_task(task_id: &str) -> bool {
    instance()
        .pool
        .as_ref()
        .is_some_and(|pool| pool.is_live(task_id))
}

/// Sets the scoped models for this process (the `--models` flag): they replace
/// `scopedModels` from the settings. `None` goes back to the settings.
pub fn set_scoped_models_override(models: Option<Vec<ScopedModel>>) {
    instance().scoped_override = models;
}

/// The `--models` override as a flag value (`id` or `id:effort`, comma
/// separated), for passing on to nested children. `None` when no override is
/// set, or when it is empty.
pub fn scoped_models_override_flag() -> Option<String> {
    let entries = instance().scoped_override.clone()?;
    let value = entries
        .iter()
        .map(|entry| match &entry.effort {
            Some(level) => format!("{}:{level}", entry.model),
            None => entry.model.clone(),
        })
        .collect::<Vec<_>>()
        .join(",");
    (!value.is_empty()).then_some(value)
}

/// Whether a run-only scope (`--models`) is set. The TUI keeps its picker save
/// to the settings file while it is, so the run's scope stays as the flag set it.
pub fn scoped_models_override_active() -> bool {
    instance().scoped_override.is_some()
}

/// The scope a dispatch uses now: the session override, else `scopedModels`
/// from the settings, resolved against `available_models`. Empty: no scope.
pub fn current_scope(cwd: &Path, available_models: &[Model]) -> Vec<ResolvedScoped> {
    let override_models = instance().scoped_override.clone();
    scope_from(cwd, available_models, override_models)
}

fn scope_from(
    cwd: &Path,
    available_models: &[Model],
    override_models: Option<Vec<ScopedModel>>,
) -> Vec<ResolvedScoped> {
    let entries = override_models
        .or_else(|| SettingsManager::create(cwd, hoocode_code_paths::agent_dir()).scoped_models());
    resolve_scoped_models(&entries.unwrap_or_default(), available_models)
}

/// The shared pool for `cwd`, created on first use. `available_models` (the
/// caller's available models) is snapshotted then, for deriving model
/// categories; later calls reuse the pool. Every call refreshes the pool's
/// scope from the current settings and the `--models` override, so a picker
/// save reaches the next dispatch from any caller.
pub fn get_subagent_pool(cwd: &Path, available_models: &[Model]) -> SubagentPool {
    // Read before taking the lock: `current_scope` takes it too.
    let scope = current_scope(cwd, available_models);
    let mut instance = instance();
    let pool = match instance
        .override_pool
        .clone()
        .or_else(|| instance.pool.clone())
    {
        Some(pool) => pool,
        None => create_pool(&mut instance, cwd, available_models, scope.clone()),
    };
    pool.set_scope(scope);
    pool
}

fn create_pool(
    instance: &mut Instance,
    cwd: &Path,
    available_models: &[Model],
    scope: Vec<ResolvedScoped>,
) -> SubagentPool {
    let manager = SettingsManager::create(cwd, hoocode_code_paths::agent_dir());
    // One-level deep merge, the same rule the rest of the codebase uses.
    let settings = deep_merge_settings(&manager.global_settings(), &manager.project_settings());
    let pool = SubagentPool::new(SubagentPoolOptions {
        limits: SubagentLimitSettings::from_manager(&manager),
        executable: spawn_command(),
        cwd: Some(cwd.to_path_buf()),
        skill_paths: instance.skill_paths.clone(),
        // The root pool's concurrency at depth 0, the nested one below it.
        max_concurrency: Some(pool_concurrency_for_depth(
            Some(manager.subagent_concurrency() as f64),
            Some(manager.nested_subagent_concurrency() as f64),
            &ProcessEnv,
        ) as usize),
        settings: Some(CategorySettings::from_settings(&settings)),
        available_models: available_models.to_vec(),
        scope,
        clearance: clearance_relay(),
        native_host: native_child_host(),
        ..Default::default()
    });
    wire_progress_to_task_store(&pool);
    wire_live_events(&pool);
    instance.pool = Some(pool.clone());
    pool
}

/// Forwards every child event to the live sink (T3.1): the pool's events, run
/// through [`LiveForwarder`] (text deltas coalesced, a run's end flushed).
/// `create_pool` calls it; public so a test can attach it to its own pool.
pub fn wire_live_events(pool: &SubagentPool) {
    let forwarder = Mutex::new(LiveForwarder::default());
    pool.on(move |event| {
        let sink = LIVE_SINK.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(sink) = sink else { return };
        let pairs = forwarder.lock().unwrap_or_else(|e| e.into_inner()).forward(
            event,
            Instant::now(),
            sink.throttle,
        );
        for (task_id, value) in pairs {
            (sink.send)(task_id, value);
        }
    });
}

/// Live subagent detail on the task panel's roster row (keyed by the pool task
/// id): which attempt is running, on which model, how long is left, and — when
/// it ends — how it ended.
///
/// The panel used to show only the running tool and a stopwatch, so a retry on
/// a different model, a run that was cut short and a run that failed looked
/// identical from the outside. Everything here comes from pool events, so the
/// row never guesses.
fn wire_progress_to_task_store(pool: &SubagentPool) {
    pool.on(|event| {
        let Some(task_id) = event.data.get("task_id").and_then(Value::as_str) else {
            return;
        };
        let inner = &event.data["event"];
        if inner.get("type").and_then(Value::as_str) == Some(live_tree::EVENT) {
            live_tree::place(task_id, inner.get("tree"));
            return;
        }
        let patch = match event.name {
            "task_started" => TaskAgentPatch {
                activity: Some("starting".into()),
                attempt: event
                    .data
                    .get("attempt")
                    .and_then(Value::as_u64)
                    .map(|n| n as u32),
                model: event
                    .data
                    .get("model")
                    .and_then(Value::as_str)
                    .map(String::from),
                deadline_at: event.data.get("deadline_at").and_then(Value::as_u64),
                outcome: None,
                cause: None,
                ..Default::default()
            },
            "task_progress" => {
                // What the agent does stays until it does something else, so its
                // row does not blink between two calls.
                let activity = match inner.get("type").and_then(Value::as_str) {
                    Some("tool_execution_start") => live_tree::activity_words(
                        inner.get("toolName").and_then(Value::as_str).unwrap_or(""),
                        &crate::live::tool_subject(inner.get("args")),
                    ),
                    Some("turn_end") => "thinking".to_string(),
                    _ => return,
                };
                TaskAgentPatch {
                    activity: Some(activity),
                    ..Default::default()
                }
            }
            // A child parked on a person: shown, not a terminal event.
            "task_clearance" => TaskAgentPatch {
                activity: Some(
                    if event.data.get("held").and_then(Value::as_bool) == Some(true) {
                        live_tree::ask_words(
                            event.data.get("tool").and_then(Value::as_str).unwrap_or(""),
                        )
                    } else {
                        "working".to_string()
                    },
                ),
                ..Default::default()
            },
            name if name.starts_with("task_") && name != "task_progress" => {
                // Every terminal event: record how it ended so the row keeps
                // saying something useful after the run is gone.
                let status = event
                    .data
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or(match name {
                        "task_done" => "complete",
                        "task_failed" => "failed",
                        "task_stalled" => "stalled",
                        "task_timeout" => "timeout",
                        _ => "cancelled",
                    })
                    .to_string();
                TaskAgentPatch {
                    activity: Some(String::new()),
                    outcome: Some(status),
                    confidence: event.data.get("confidence").and_then(Value::as_f64),
                    cause: event
                        .data
                        .get("cause")
                        .and_then(Value::as_str)
                        .or_else(|| event.data.get("error").and_then(Value::as_str))
                        .map(str::to_string),
                    ..Default::default()
                }
            }
            _ => return,
        };
        task_store().patch_agent(task_id, patch);
    });
}

/// The shared pool if one exists (never creates it).
pub fn peek_subagent_pool() -> Option<SubagentPool> {
    let instance = instance();
    instance
        .override_pool
        .clone()
        .or_else(|| instance.pool.clone())
}

/// Update the skill paths forwarded to every subagent.
pub fn update_subagent_skill_paths(paths: Vec<String>) {
    let mut instance = instance();
    instance.skill_paths = paths.clone();
    if let Some(pool) = &instance.pool {
        pool.update_skill_paths(paths);
    }
}

/// Dispose and clear the shared pool (shutdown, test isolation).
pub fn dispose_subagent_pool() {
    let pool = {
        let mut instance = instance();
        instance.skill_paths.clear();
        instance.pool.take()
    };
    if let Some(pool) = pool {
        pool.dispose();
    }
}

/// Inject a pool for tests; `None` clears the override.
pub fn set_subagent_pool_for_testing(pool: Option<SubagentPool>) {
    instance().override_pool = pool;
}
