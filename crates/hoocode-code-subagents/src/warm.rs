//! `core/warm-subagent-pool.ts` and `warm-subagent-pool-instance.ts`: warm
//! subagent workers (experimental, opt-in via `--warm-subagents` /
//! `warmSubagents`; default off).
//!
//! The cold pool re-execs the CLI for every dispatch. A warm worker keeps a
//! child running in RPC mode and hands it one task at a time: `new_session`
//! resets it between tasks, `prompt` runs a task, `agent_end` ends it, and the
//! answer and usage are pulled inline (no result.json round-trip). Workers are
//! pinned per (agent type, model, provider): RPC cannot swap the system prompt
//! or tools per prompt. Any worker failure is a [`WarmWorkerError`] so the
//! caller falls back to the cold pool.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use hoocode_ai_types::Model;
use hoocode_code_agent_session::stats::FROM_EARLIER_TURN_PREFIX;
use hoocode_code_resources::{
    load_agent_registry, AgentRegistry, LoadAgentRegistryOptions, MODEL_INHERIT,
};
use hoocode_code_rpc::client::{RpcClient, RpcClientOptions};
use hoocode_code_settings::{deep_merge_settings, SettingsManager};
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::depth::{
    current_subagent_depth, inherited_tier_base, pool_concurrency_for_depth,
    resolve_max_subagent_depth, tool_allowlist_needs_mcp, ProcessEnv, SubagentEnv,
    SUBAGENT_DEPTH_ENV, SUBAGENT_SKIP_MCP_ENV,
};
use crate::limits::DEFAULT_QUEUE_PER_SLOT;
use crate::limits::{SubagentLimitSettings, SubagentLimits};
use crate::model_categories::{select_model, CategorySettings, ModelRequest, ModelSelection};
use crate::pool::subagent_disallowed_tools;
use hoocode_code_models::ResolvedScoped;

/// Usage totals pulled from a worker after a task.
#[derive(Debug, Clone, PartialEq)]
pub struct WarmUsage {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub cost: f64,
}

/// Outcome of one task on a warm worker.
#[derive(Debug, Clone, PartialEq)]
pub struct WarmRunResult {
    pub ok: bool,
    /// `complete`, `failed` or `cancelled`.
    pub status: &'static str,
    /// The subagent's final assistant text.
    pub summary: String,
    pub usage: Option<WarmUsage>,
    pub error: Option<String>,
}

impl WarmRunResult {
    /// A run stopped by its caller (`AgentOutput(cancel: true)` or an abort).
    pub fn cancelled() -> Self {
        Self {
            ok: false,
            status: "cancelled",
            summary: String::new(),
            usage: None,
            error: Some("cancelled".into()),
        }
    }
}

/// What selects and configures a worker.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WarmDispatchOptions {
    pub agent_type: String,
    pub cwd: PathBuf,
    /// The caller's ask: a category, a scoped name, or a model id.
    pub model: Option<String>,
    pub provider: Option<String>,
    /// The dispatching session's own model: the default when nothing is asked.
    pub inherited_model: Option<String>,
    /// The explicit `effort` (a thinking level name).
    pub effort: Option<String>,
}

/// An infrastructure failure (crash, timeout, protocol error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmWorkerError(pub String);

impl std::fmt::Display for WarmWorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WarmWorkerError {}

/// Reports the tool a worker is running (`""` between tools).
pub type WarmProgressCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// The spawn command: executable and prefix args.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnCommand {
    pub executable: PathBuf,
    pub prefix_args: Vec<String>,
}

static NEXT_WORKER: AtomicU64 = AtomicU64::new(1);
/// Minted tier C identities for warm workers, unique per worker boot.
static NEXT_WORKER_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// One long-lived RPC child pinned to a single agent configuration.
pub struct WarmSubagentWorker {
    pub key: String,
    id: u64,
    client: RpcClient,
    alive: bool,
    /// The tier C identity tag minted for this boot (`None` when the session
    /// has no shared helper). Ended with the worker in [`WarmSubagentPool`].
    identity_tag: Option<String>,
}

impl WarmSubagentWorker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        key: String,
        options: &WarmDispatchOptions,
        env: Vec<(String, String)>,
        registry: &AgentRegistry,
        skill_paths: &[String],
        selection: &ModelSelection,
        limits: SubagentLimits,
        spawn: Option<&SpawnCommand>,
        identity_tag: Option<String>,
    ) -> Self {
        let (executable, prefix_args) = match spawn {
            Some(spawn) => (Some(spawn.executable.clone()), spawn.prefix_args.clone()),
            None => (None, Vec::new()),
        };
        let client = RpcClient::new(RpcClientOptions {
            executable,
            prefix_args,
            cwd: Some(options.cwd.clone()),
            env,
            args: build_worker_args(options, registry, skill_paths, selection, limits),
            ..Default::default()
        });
        Self {
            key,
            id: NEXT_WORKER.fetch_add(1, Ordering::Relaxed),
            client,
            alive: true,
            identity_tag,
        }
    }

    /// Deregister the minted tier C identity, if any (spec D5). Best effort.
    async fn end_identity(&mut self) {
        if let (Some(tag), Some(host)) = (
            self.identity_tag.take(),
            crate::instance::native_child_host(),
        ) {
            host.child_ended(&tag).await;
        }
    }

    /// Boot the child.
    pub async fn start(&mut self) -> Result<(), WarmWorkerError> {
        self.client.start().await.map_err(|e| {
            self.alive = false;
            WarmWorkerError(e.0)
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive
    }

    /// Run one task to completion. An infra failure is a
    /// [`WarmWorkerError`] (the worker is then dead); a task that ran but
    /// failed is `ok: false`.
    pub async fn run(
        &mut self,
        prompt: &str,
        on_activity: Option<WarmProgressCallback>,
        timeout: Duration,
    ) -> Result<WarmRunResult, WarmWorkerError> {
        if !self.alive {
            return Err(WarmWorkerError("worker is not alive".into()));
        }
        // The tool the child is running, cleared between tools and at turn end.
        let progress = on_activity.clone().map(|on_activity| {
            self.client.on_event(move |event: &Value| {
                match event.get("type").and_then(Value::as_str) {
                    Some("tool_execution_start") => {
                        on_activity(event.get("toolName").and_then(Value::as_str).unwrap_or(""))
                    }
                    Some("tool_execution_end") | Some("turn_end") => on_activity(""),
                    _ => {}
                }
            })
        });
        let outcome = self.run_inner(prompt, timeout).await;
        drop(progress);
        if let Some(on_activity) = on_activity {
            on_activity("");
        }
        outcome.map_err(|e| {
            // The child is no longer trustworthy: the pool discards it.
            self.alive = false;
            WarmWorkerError(e)
        })
    }

    async fn run_inner(
        &mut self,
        prompt: &str,
        timeout: Duration,
    ) -> Result<WarmRunResult, String> {
        let events = self
            .client
            .prompt_and_wait(prompt, None, timeout)
            .await
            .map_err(|e| e.0)?;
        let failure = first_turn_error(&events);
        // The text may be stale narration when the worker made tool calls
        // after it; say so in the summary.
        let summary = match self
            .client
            .get_last_assistant_text_with_origin()
            .await
            .map_err(|e| e.0)?
        {
            Some((text, true)) => format!("{FROM_EARLIER_TURN_PREFIX}{text}"),
            Some((text, false)) => text,
            None => String::new(),
        };
        let usage = self.read_usage().await;
        Ok(match failure {
            Some(error) => WarmRunResult {
                ok: false,
                status: "failed",
                summary,
                usage,
                error: Some(error),
            },
            None => WarmRunResult {
                ok: true,
                status: "complete",
                summary,
                usage,
                error: None,
            },
        })
    }

    /// Reset the conversation for the next task.
    pub async fn reset(&mut self) -> Result<(), WarmWorkerError> {
        if !self.alive {
            return Ok(());
        }
        self.client
            .new_session(None)
            .await
            .map(|_| ())
            .map_err(|e| {
                self.alive = false;
                WarmWorkerError(e.0)
            })
    }

    /// Stop the worker. Its Shell commands run in process groups of their
    /// own, which stopping the worker does not reach, so they are killed
    /// first, while the worker still holds them.
    pub async fn dispose(&mut self) {
        self.alive = false;
        // Freeze the worker, kill what it started, and let it go on to take
        // its SIGTERM; all while the client holds the worker unreaped.
        #[cfg(unix)]
        let before: Box<dyn FnOnce(u32) + Send> = Box::new(|pid| {
            // Our own unreaped worker (the client holds it). If the walk
            // unwinds, the guard kills the stopped worker rather than leave it.
            let mut stopped = crate::lifeguard::StoppedGuard::new();
            stopped.stop_pid(pid);
            crate::lifeguard::kill_trees(&[pid], &crate::lifeguard::ProcTable);
            // SAFETY: as above; it must run again to take its SIGTERM.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGCONT);
            }
            stopped.disarm();
        });
        #[cfg(unix)]
        self.client.stop_with(Some(before)).await;
        #[cfg(not(unix))]
        self.client.stop().await;
    }

    async fn read_usage(&self) -> Option<WarmUsage> {
        let stats = self.client.get_session_stats().await.ok()?;
        let tokens = &stats["tokens"];
        let num = |v: &Value| v.as_f64().unwrap_or(0.0);
        Some(WarmUsage {
            input: num(&tokens["input"]),
            output: num(&tokens["output"]),
            cache_read: num(&tokens["cacheRead"]),
            cache_write: num(&tokens["cacheWrite"]),
            cost: num(&stats["cost"]),
        })
    }
}

/// The first turn that ended in error/abort: its message, else `turn <reason>`.
fn first_turn_error(events: &[Value]) -> Option<String> {
    events.iter().find_map(|event| {
        if event.get("type").and_then(Value::as_str) != Some("turn_end") {
            return None;
        }
        let message = event.get("message")?;
        let reason = message.get("stopReason").and_then(Value::as_str)?;
        if reason != "error" && reason != "aborted" {
            return None;
        }
        Some(
            message
                .get("errorMessage")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("turn {reason}")),
        )
    })
}

/// The RPC child's arguments: the agent-config part of the cold pool's
/// (system prompt, tools, model/provider, turn cap, skills), without the
/// one-shot `--mode json` / `--session` / `--task-id` / prompt.
fn build_worker_args(
    options: &WarmDispatchOptions,
    registry: &AgentRegistry,
    skill_paths: &[String],
    selection: &ModelSelection,
    limits: SubagentLimits,
) -> Vec<String> {
    let mut args = Vec::new();
    let def = registry.get(&options.agent_type);
    if let Some(prompt) = def.map(|d| &d.prompt).filter(|p| !p.is_empty()) {
        args.extend(["--system-prompt".into(), prompt.clone()]);
    }
    let child_depth = current_subagent_depth(&ProcessEnv) + 1;
    let can_child_delegate = def.and_then(|d| d.delegate) == Some(true)
        && child_depth < resolve_max_subagent_depth(None, &ProcessEnv);
    let mut tools = def.and_then(|d| d.tools.clone());
    if can_child_delegate {
        if let Some(tools) = &mut tools {
            for t in ["Agent", "AgentOutput"] {
                if !tools.iter().any(|x| x == t) {
                    tools.push(t.into());
                }
            }
        }
    }
    if let Some(tools) = tools.filter(|t| !t.is_empty()) {
        args.extend(["--tools".into(), tools.join(",")]);
    }
    let disallowed = subagent_disallowed_tools(def.and_then(|d| d.disallowed_tools.as_deref()));
    args.extend(["--disallowed-tools".into(), disallowed.join(",")]);
    if can_child_delegate {
        args.push("--enable-subagents".into());
        if let Some(to) = def
            .and_then(|d| d.delegate_to.as_ref())
            .filter(|t| !t.is_empty())
        {
            args.extend(["--delegate-allow".into(), to.join(",")]);
        }
    }
    if let Some(model) = &selection.model {
        args.extend(["--model".into(), model.clone()]);
    }
    if let Some(level) = &selection.effort {
        args.extend(["--thinking".into(), level.as_str().into()]);
    }
    // A run-only scope (`--models`) reaches nested children, so their
    // subagents stay within it. An explicit `--model` still wins in the child.
    if let Some(models) = crate::instance::scoped_models_override_flag() {
        args.extend(["--models".into(), models]);
    }
    if let Some(provider) = options.provider.as_ref().filter(|p| !p.is_empty()) {
        if selection.model.as_ref().is_none_or(|m| !m.contains('/')) {
            args.extend(["--provider".into(), provider.clone()]);
        }
    }
    let max_turns = limits.turns_for(def.and_then(|d| d.max_turns));
    args.extend(["--max-turns".into(), max_turns.to_string()]);
    for path in skill_paths {
        args.extend(["--skill".into(), path.clone()]);
    }
    args
}

#[derive(Default)]
struct WarmState {
    idle: HashMap<String, Vec<WarmSubagentWorker>>,
    reclaim_timers: HashMap<u64, JoinHandle<()>>,
    live_count: HashMap<String, usize>,
    /// Dispatches waiting for a slot. The slots themselves are the semaphore
    /// on `WarmInner`: the cap the warm pool was missing. It used to boot one
    /// worker per dispatch with no ceiling, so a burst of background runs
    /// started a burst of processes with nothing counting them and nothing
    /// telling the lifeguard.
    waiting: usize,
    skill_paths: Vec<String>,
    registry: Option<Arc<AgentRegistry>>,
    scope: Vec<ResolvedScoped>,
    disposed: bool,
}

struct WarmInner {
    cwd: PathBuf,
    settings: Option<CategorySettings>,
    available_models: Vec<Model>,
    max_per_key: usize,
    /// Workers running at once, across every key (default: the root concurrency).
    max_in_flight: usize,
    /// Dispatches allowed to wait for one (default: `subagentQueuePerSlot` per slot).
    max_waiting: usize,
    /// One permit per running dispatch, taken at admission and held until the
    /// dispatch returns. Taken before the worker boots, so a burst cannot all
    /// boot at once.
    slots: Arc<tokio::sync::Semaphore>,
    idle_ttl: Duration,
    spawn: Option<SpawnCommand>,
    /// The resolved limits: turn cap and the run deadline.
    limits: SubagentLimits,
    state: Mutex<WarmState>,
}

/// `WarmSubagentPool` options.
#[derive(Debug, Clone)]
pub struct WarmSubagentPoolOptions {
    pub cwd: PathBuf,
    pub settings: Option<CategorySettings>,
    pub skill_paths: Vec<String>,
    pub available_models: Vec<Model>,
    /// The scoped models subagents may use (resolved). Empty: no scope.
    pub scope: Vec<ResolvedScoped>,
    /// Idle workers kept per configuration (default 2).
    pub max_per_key: usize,
    /// Workers running at once across every key. Per depth, as the cold pool's:
    /// the root concurrency at depth 0, the nested concurrency below it. This
    /// counter is separate from the cold pool's.
    pub max_in_flight: usize,
    /// Dispatches allowed to wait for a free worker: [`DEFAULT_QUEUE_PER_SLOT`]
    /// times `max_in_flight` from [`Self::for_depth`].
    pub max_waiting: usize,
    /// An idle worker is reclaimed after this long (default 30s).
    pub idle_ttl: Duration,
    /// Spawn command override (tests); default: this executable.
    pub spawn: Option<SpawnCommand>,
    /// The `subagent*` limit settings. Resolved against the process
    /// environment when the pool is built.
    pub limits: SubagentLimitSettings,
}

impl WarmSubagentPoolOptions {
    /// Options for a pool in this process, sized for this process's depth.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self::for_depth(cwd, None, None, &ProcessEnv)
    }

    /// Options sized for the depth in `env`: `max_in_flight` is the per-depth
    /// concurrency (the same rule as the cold pool), and `max_waiting` is
    /// [`DEFAULT_QUEUE_PER_SLOT`] times that. A caller that reads the settings
    /// sets `max_waiting` from `subagentQueuePerSlot` instead.
    pub fn for_depth(
        cwd: impl Into<PathBuf>,
        root_setting: Option<f64>,
        nested_setting: Option<f64>,
        env: &impl SubagentEnv,
    ) -> Self {
        let max_in_flight = pool_concurrency_for_depth(root_setting, nested_setting, env) as usize;
        Self {
            cwd: cwd.into(),
            settings: None,
            skill_paths: Vec::new(),
            available_models: Vec::new(),
            scope: Vec::new(),
            limits: SubagentLimitSettings::default(),
            max_per_key: 2,
            max_in_flight,
            max_waiting: max_in_flight * DEFAULT_QUEUE_PER_SLOT,
            idle_ttl: Duration::from_millis(30_000),
            spawn: None,
        }
    }
}

/// Warm workers keyed by configuration: hands out an idle worker (or boots
/// one), and on release resets it and parks it with an idle-TTL reclaim.
#[derive(Clone)]
pub struct WarmSubagentPool {
    inner: Arc<WarmInner>,
}

impl WarmSubagentPool {
    pub fn new(options: WarmSubagentPoolOptions) -> Self {
        let env: HashMap<String, String> = std::env::vars().collect();
        let limits = SubagentLimits::resolve(&options.limits, &env);
        Self {
            inner: Arc::new(WarmInner {
                cwd: options.cwd,
                settings: options.settings,
                available_models: options.available_models,
                max_per_key: options.max_per_key,
                max_in_flight: options.max_in_flight,
                max_waiting: options.max_waiting,
                slots: Arc::new(tokio::sync::Semaphore::new(options.max_in_flight)),
                idle_ttl: options.idle_ttl,
                spawn: options.spawn,
                limits,
                state: Mutex::new(WarmState {
                    skill_paths: options.skill_paths,
                    ..Default::default()
                }),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, WarmState> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn update_skill_paths(&self, paths: Vec<String>) {
        self.state().skill_paths = paths;
    }

    /// Replace the scoped models subagents may use. Applies to workers that
    /// start after this call.
    pub fn set_scope(&self, scope: Vec<ResolvedScoped>) {
        self.state().scope = scope;
    }

    /// The model and effort a dispatch runs on, from the agent's pin, the ask
    /// and the session's model. An inherited-model retry is not built here.
    fn selection(&self, options: &WarmDispatchOptions) -> ModelSelection {
        let pin = self
            .registry()
            .get(&options.agent_type)
            .and_then(|d| d.model.clone())
            .filter(|m| !m.is_empty() && m != MODEL_INHERIT);
        let scope = self.state().scope.clone();
        select_model(
            &ModelRequest {
                ask: options.model.clone().filter(|m| !m.is_empty()),
                effort: options.effort.clone(),
                pin,
                inherited: options.inherited_model.clone().filter(|m| !m.is_empty()),
                tier_base: inherited_tier_base(&ProcessEnv),
            },
            self.inner.settings.as_ref(),
            &self.inner.available_models,
            &scope,
        )
    }

    /// Use this registry instead of loading one for the pool's cwd.
    pub fn set_registry(&self, registry: AgentRegistry) {
        self.state().registry = Some(Arc::new(registry));
    }

    fn registry(&self) -> Arc<AgentRegistry> {
        if let Some(registry) = self.state().registry.clone() {
            return registry;
        }
        let registry = Arc::new(load_agent_registry(&LoadAgentRegistryOptions::new(
            self.inner.cwd.to_string_lossy(),
        )));
        self.state().registry = Some(registry.clone());
        registry
    }

    /// A registry agent is poolable unless it is a fork agent.
    pub fn is_poolable(&self, agent_type: &str) -> bool {
        self.registry()
            .get(agent_type)
            .is_some_and(|d| d.fork != Some(true))
    }

    fn key_for(&self, options: &WarmDispatchOptions, selection: &ModelSelection) -> String {
        format!(
            "{}::{}::{}::{}",
            options.agent_type,
            selection.model.as_deref().unwrap_or("default"),
            selection
                .effort
                .as_ref()
                .map(|l| l.as_str())
                .unwrap_or("default"),
            options.provider.as_deref().unwrap_or("default")
        )
    }

    /// The child's environment additions: depth + 1, MCP skipped for an
    /// MCP-free allowlist. (hoocode also deletes the deferred-MCP flag, but
    /// its RpcClient spreads the parent environment back over it.)
    ///
    /// `identity_tag` (spec D5) is the worker boot's unique tier C key. It is
    /// always `None` here: a warm rpc worker has no parent channel to ask
    /// EnsureHelper through (rpc installs no clearance relay), so a minted
    /// identity would offer shared tools whose every call fails. No identity
    /// is minted and no tag is ended with the worker.
    fn child_env(
        &self,
        agent_type: &str,
        identity_tag: Option<&str>,
    ) -> (Vec<(String, String)>, bool) {
        let mut env = vec![
            (
                format!("HOOCODE_{SUBAGENT_DEPTH_ENV}"),
                (current_subagent_depth(&ProcessEnv) + 1).to_string(),
            ),
            // The resolved Shell default, as the cold pool passes it.
            (
                crate::lifeguard::SHELL_DEFAULT_TIMEOUT_ENV.into(),
                self.inner.limits.shell_timeout_secs.to_string(),
            ),
            // Internal: this rpc worker has no client to answer approvals, so
            // its own gate stays open. Its children inherit the parent policy.
            (hoocode_code_permissions::WARM_WORKER_ENV.into(), "1".into()),
        ];
        let registry = self.registry();
        let tools = registry.get(agent_type).and_then(|d| d.tools.as_deref());
        if !tool_allowlist_needs_mcp(tools) {
            env.push((format!("HOOCODE_{SUBAGENT_SKIP_MCP_ENV}"), "1".into()));
        }
        let _ = identity_tag;
        (env, false)
    }

    /// Run a task on a warm worker: acquire (reuse or boot), run, release.
    pub async fn dispatch(
        &self,
        prompt: &str,
        options: &WarmDispatchOptions,
        on_activity: Option<WarmProgressCallback>,
    ) -> Result<WarmRunResult, WarmWorkerError> {
        self.dispatch_cancellable(prompt, options, on_activity, std::future::pending())
            .await
    }

    /// [`Self::dispatch`] that stops when `cancel` resolves: a dispatch still
    /// waiting for a slot gives up, and a running task is dropped and its
    /// worker discarded (disposing it stops the child). Either way the result
    /// is `cancelled`, never a late `complete`.
    pub async fn dispatch_cancellable(
        &self,
        prompt: &str,
        options: &WarmDispatchOptions,
        on_activity: Option<WarmProgressCallback>,
        cancel: impl std::future::Future<Output = ()>,
    ) -> Result<WarmRunResult, WarmWorkerError> {
        tokio::pin!(cancel);
        // The same admission control the cold pool has: a burst of background
        // runs is queued up to `max_waiting`, then refused, never turned into a
        // burst of processes. The slot is taken under the same lock as the
        // check, so two dispatches cannot both see the last one free.
        let slot = {
            let mut state = self.state();
            if state.disposed {
                return Err(WarmWorkerError("warm pool disposed".into()));
            }
            match Arc::clone(&self.inner.slots).try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    if state.waiting >= self.inner.max_waiting {
                        // Read the permits directly: `load` takes the state lock.
                        let running = self
                            .inner
                            .max_in_flight
                            .saturating_sub(self.inner.slots.available_permits());
                        return Err(WarmWorkerError(format!(
                            "Warm subagent pool is saturated ({} running, {} waiting). Try again once one finishes.",
                            running, state.waiting
                        )));
                    }
                    state.waiting += 1;
                    None
                }
            }
        };
        let slot = match slot {
            Some(permit) => permit,
            None => {
                let admitted = tokio::select! {
                    admitted = Arc::clone(&self.inner.slots).acquire_owned() => Some(admitted),
                    _ = &mut cancel => None,
                };
                {
                    let mut state = self.state();
                    state.waiting = state.waiting.saturating_sub(1);
                }
                match admitted {
                    Some(admitted) => {
                        admitted.map_err(|_| WarmWorkerError("warm pool disposed".into()))?
                    }
                    None => return Ok(WarmRunResult::cancelled()),
                }
            }
        };
        // Held to the end of the dispatch, on every return path below.
        let _slot = slot;
        // Asked to stop while waiting for the slot: never boot a worker for it.
        let stopped = tokio::select! {
            biased;
            _ = &mut cancel => true,
            _ = std::future::ready(()) => false,
        };
        if stopped {
            return Ok(WarmRunResult::cancelled());
        }
        let mut worker = self.acquire(options).await?;
        // The same base deadline the cold pool's lifeguard uses, for every type.
        // A flat 3 minutes killed `code-review` runs the cold pool allowed to run longer.
        let timeout = Duration::from_millis(self.inner.limits.deadline_ms);
        // The same child prompt the cold paths build (card 9, 4i).
        let task = crate::pool::child_prompt(prompt);
        let outcome = {
            let run = worker.run(&task, on_activity, timeout);
            tokio::pin!(run);
            tokio::select! {
                outcome = &mut run => Some(outcome),
                _ = &mut cancel => None,
            }
        };
        let Some(outcome) = outcome else {
            // The task is dropped mid-run; the worker is in an unknown state.
            self.discard(worker).await;
            return Ok(WarmRunResult::cancelled());
        };
        match outcome {
            Ok(result) => {
                self.release(worker).await;
                Ok(result)
            }
            Err(error) => {
                self.discard(worker).await;
                Err(error)
            }
        }
    }

    async fn acquire(
        &self,
        options: &WarmDispatchOptions,
    ) -> Result<WarmSubagentWorker, WarmWorkerError> {
        let selection = self.selection(options);
        let key = self.key_for(options, &selection);
        loop {
            let parked = {
                let mut state = self.state();
                let worker = state.idle.get_mut(&key).and_then(Vec::pop);
                if let Some(worker) = &worker {
                    if let Some(timer) = state.reclaim_timers.remove(&worker.id) {
                        timer.abort();
                    }
                }
                worker
            };
            let Some(mut worker) = parked else { break };
            if worker.is_alive() {
                return Ok(worker);
            }
            // Died while parked: drop it and try the next.
            self.dec_live(&key);
            worker.dispose().await;
        }
        let skill_paths = self.state().skill_paths.clone();
        // The tier C identity for this boot (spec D5): unique per worker,
        // ended with it. `None` until the host mints one from the tag.
        let tag = format!(
            "warm-{}",
            NEXT_WORKER_IDENTITY.fetch_add(1, Ordering::Relaxed)
        );
        let (env, minted) = self.child_env(&options.agent_type, Some(&tag));
        let mut worker = WarmSubagentWorker::new(
            key.clone(),
            options,
            env,
            &self.registry(),
            &skill_paths,
            &selection,
            self.inner.limits,
            self.inner.spawn.as_ref(),
            minted.then_some(tag),
        );
        *self.state().live_count.entry(key.clone()).or_insert(0) += 1;
        if let Err(error) = worker.start().await {
            self.dec_live(&key);
            return Err(error);
        }
        Ok(worker)
    }

    async fn release(&self, mut worker: WarmSubagentWorker) {
        if self.state().disposed || !worker.is_alive() {
            return self.discard(worker).await;
        }
        if worker.reset().await.is_err() {
            return self.discard(worker).await;
        }
        let rejected = {
            let mut state = self.state();
            let parked = state.idle.entry(worker.key.clone()).or_default();
            if parked.len() >= self.inner.max_per_key {
                Some(worker)
            } else {
                let (id, key) = (worker.id, worker.key.clone());
                parked.push(worker);
                let pool = self.clone();
                let ttl = self.inner.idle_ttl;
                let timer = tokio::spawn(async move {
                    tokio::time::sleep(ttl).await;
                    pool.reclaim(&key, id).await;
                });
                state.reclaim_timers.insert(id, timer);
                None
            }
        };
        if let Some(worker) = rejected {
            self.discard(worker).await;
        }
    }

    async fn reclaim(&self, key: &str, id: u64) {
        let worker = {
            let mut state = self.state();
            state.reclaim_timers.remove(&id);
            let parked = state.idle.get_mut(key);
            parked.and_then(|p| p.iter().position(|w| w.id == id).map(|i| p.remove(i)))
        };
        if let Some(worker) = worker {
            self.discard(worker).await;
        }
    }

    async fn discard(&self, mut worker: WarmSubagentWorker) {
        if let Some(timer) = self.state().reclaim_timers.remove(&worker.id) {
            timer.abort();
        }
        self.dec_live(&worker.key);
        // A minted tier C identity ends with its worker (spec D5).
        worker.end_identity().await;
        worker.dispose().await;
    }

    fn dec_live(&self, key: &str) {
        let mut state = self.state();
        let n = state
            .live_count
            .get(key)
            .copied()
            .unwrap_or(1)
            .saturating_sub(1);
        if n == 0 {
            state.live_count.remove(key);
        } else {
            state.live_count.insert(key.to_string(), n);
        }
    }

    /// Workers currently running a dispatch, and dispatches waiting for one.
    pub fn load(&self) -> (usize, usize) {
        let running = self
            .inner
            .max_in_flight
            .saturating_sub(self.inner.slots.available_permits());
        (running, self.state().waiting)
    }

    /// Currently parked workers.
    pub fn idle_count(&self) -> usize {
        self.state().idle.values().map(Vec::len).sum()
    }

    pub async fn dispose(&self) {
        let workers: Vec<WarmSubagentWorker> = {
            let mut state = self.state();
            if state.disposed {
                return;
            }
            state.disposed = true;
            // Dispatches waiting for a slot fail instead of waiting forever.
            self.inner.slots.close();
            for (_, timer) in state.reclaim_timers.drain() {
                timer.abort();
            }
            state.live_count.clear();
            state.idle.drain().flat_map(|(_, w)| w).collect()
        };
        for mut worker in workers {
            worker.end_identity().await;
            worker.dispose().await;
        }
    }
}

/// Warm dispatch is enabled (suffix of `HOOCODE_WARM_SUBAGENTS`, set to "1"
/// at the root from the flag or setting).
pub const WARM_SUBAGENTS_ENV: &str = "WARM_SUBAGENTS";

/// Whether warm-subagent dispatch is enabled for this process.
pub fn warm_subagents_enabled(env: &impl SubagentEnv) -> bool {
    env.var(WARM_SUBAGENTS_ENV).as_deref() == Some("1")
}

#[derive(Default)]
struct Instance {
    pool: Option<WarmSubagentPool>,
    override_pool: Option<WarmSubagentPool>,
    skill_paths: Vec<String>,
}

static INSTANCE: LazyLock<Mutex<Instance>> = LazyLock::new(Mutex::default);

fn instance() -> MutexGuard<'static, Instance> {
    INSTANCE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The shared warm pool for `cwd`, created on first use. Every call refreshes
/// the pool's scope, the same as `get_subagent_pool`.
pub fn get_warm_subagent_pool(cwd: &Path, available_models: &[Model]) -> WarmSubagentPool {
    // Read before taking the lock: `current_scope` takes the subagent lock.
    let scope = crate::instance::current_scope(cwd, available_models);
    let mut instance = instance();
    let pool = match instance
        .override_pool
        .clone()
        .or_else(|| instance.pool.clone())
    {
        Some(pool) => pool,
        None => {
            let manager = SettingsManager::create(cwd, hoocode_code_paths::agent_dir());
            // The same one-level deep merge as the cold pool.
            let settings =
                deep_merge_settings(&manager.global_settings(), &manager.project_settings());
            // The same per-depth concurrency as the cold pool at this depth.
            let concurrency = WarmSubagentPoolOptions::for_depth(
                cwd,
                Some(manager.subagent_concurrency() as f64),
                Some(manager.nested_subagent_concurrency() as f64),
                &ProcessEnv,
            );
            // The waiting queue: `subagentQueuePerSlot` (or its env) per slot.
            let limits = SubagentLimitSettings::from_manager(&manager);
            let env: HashMap<String, String> = std::env::vars().collect();
            let queue_per_slot = SubagentLimits::resolve(&limits, &env).queue_per_slot;
            let pool = WarmSubagentPool::new(WarmSubagentPoolOptions {
                settings: Some(CategorySettings::from_settings(&settings)),
                limits,
                max_waiting: concurrency.max_in_flight.saturating_mul(queue_per_slot),
                skill_paths: instance.skill_paths.clone(),
                available_models: available_models.to_vec(),
                scope: scope.clone(),
                ..concurrency
            });
            instance.pool = Some(pool.clone());
            pool
        }
    };
    pool.set_scope(scope);
    pool
}

/// Update the skill paths forwarded to new warm workers.
pub fn update_warm_subagent_skill_paths(paths: Vec<String>) {
    let mut instance = instance();
    instance.skill_paths = paths.clone();
    if let Some(pool) = &instance.pool {
        pool.update_skill_paths(paths);
    }
}

/// Inject a warm pool for tests; `None` clears the override.
pub fn set_warm_subagent_pool_for_testing(pool: Option<WarmSubagentPool>) {
    instance().override_pool = pool;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Warm rpc workers never mint tier C identities, tag or not: the
    /// worker has no parent channel to ask EnsureHelper through, so a
    /// minted identity would offer shared tools whose every call fails.
    #[test]
    fn warm_workers_mint_no_tier_c_identity() {
        let dir = tempfile::tempdir().unwrap();
        let pool = WarmSubagentPool::new(WarmSubagentPoolOptions::new(dir.path()));
        for tag in [Some("worker-1"), None] {
            let (env, minted) = pool.child_env("general-purpose", tag);
            assert!(!minted, "no identity for tag {tag:?}");
            assert!(
                env.iter().all(|(key, _)| key != "HOOCODE_AGENT_ID"),
                "no agent env for tag {tag:?}: {env:?}"
            );
        }
    }
}
