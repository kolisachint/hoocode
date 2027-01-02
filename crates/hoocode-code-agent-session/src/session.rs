//! `core/agent-session.ts`: the agent lifecycle shared by every run mode —
//! event subscription with session persistence, prompting and queues, model
//! and thinking-level management, the tool registry and system prompt, and
//! user bash runs.
//!
//! Auto-retry (`retry.rs`), compaction (`compaction.rs`) and tree navigation
//! (`tree.rs`) extend it; `runtime.rs` replaces it for /new, /resume, /fork
//! and /cd. The extension runner (12.3) plugs in later.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use hoocode_agent_core::{Agent, QueueMode as AgentQueueMode, Subscription};
use hoocode_agent_types::{
    collision_notices, AgentContext, AgentEvent, AgentLoopTurnUpdate, AgentMessage, AgentTool,
    AgentTools, BashExecutionMessage, Collision, CustomMessage, ToolOrigin, ToolSelector,
};
use hoocode_ai_types::{
    AbortSignal, AssistantMessage, Content, ImageContent, Model, TextContent, ThinkingLevel,
    UserContent, UserMessage,
};
use hoocode_code_mcp::PluginServers;
use hoocode_code_models::{clamp_effort, AuthLookup, ModelRegistry, ResolvedScoped};
use hoocode_code_prompts::BuildSystemPromptOptions;
use hoocode_code_session::{SessionManager, SESSION_FLUSH_DEADLINE};
use hoocode_code_settings::{Job, QueueMode, SettingsManager, ThinkingLevelSetting};
use hoocode_code_tool_api::{
    wrap_tool_definitions, SessionBranch, ToolContext, ToolContextFactory, ToolDefinition,
    TruncationOptions,
};
use hoocode_code_tool_bash::{
    execute_bash_with_operations, BashExecutorOptions, BashOperations, BashResult,
    LocalBashOperations,
};

use crate::auth_guidance::{
    format_auth_failed_message, format_no_api_key_found_message, format_no_model_selected_message,
};
use crate::auto_name::{AutoNameMode, AutoNameState};
use crate::compaction::{CompactionReason, CompactionState};
use crate::hooks::{
    ExtensionError, ExtensionHooks, NoExtensions, ResourceLoader, SessionEvent, SessionStartEvent,
    TemplateKind,
};
use crate::mcp::{McpHub, SHUTDOWN_WAIT, STARTUP_WAIT};
use crate::plugin_source::PluginSource;
use crate::retry::RetryState;
use crate::stats::{self, ContextUsage, ForkableMessage, SessionStats, TranscriptSelection};
use hoocode_agent_compaction::CompactionResult;

/// `DEFAULT_THINKING_LEVEL`.
pub const DEFAULT_THINKING_LEVEL: ThinkingLevel = ThinkingLevel::Off;

/// `THINKING_LEVELS`: what a session without a model offers.
const THINKING_LEVELS: [ThinkingLevel; 5] = [
    ThinkingLevel::Off,
    ThinkingLevel::Minimal,
    ThinkingLevel::Low,
    ThinkingLevel::Medium,
    ThinkingLevel::High,
];

/// Tools active by default, in the order the model sees them: Read, Shell,
/// Edit, Write, AskUserQuestion and the Cron tools. The
/// rest follow.
pub const DEFAULT_ACTIVE_TOOL_NAMES: [&str; 8] = [
    "Read",
    "Shell",
    "Edit",
    "Write",
    "AskUserQuestion",
    "CronCreate",
    "CronList",
    "CronDelete",
];

/// The kind of work an agent file's `model:` names, when it names no model.
fn agent_job(model: Option<&str>) -> Option<String> {
    Job::parse(model?).map(|job| job.as_str().to_string())
}

/// The "Models" section of the system prompt: the models the person chose, by
/// kind of work, and the tools that make pictures and clips. `None` when there
/// is nothing to choose between. `agents`: the session can start agents.
fn models_section(scoped: &[ResolvedScoped], agents: bool, tools: &[String]) -> Option<String> {
    let mut rows: Vec<(&str, String, &str)> = Vec::new();
    let mut jobs: Vec<Job> = Vec::new();
    for job in Job::ALL.into_iter().filter(|_| agents) {
        let Some(entry) = scoped
            .iter()
            .find(|entry| entry.category.map(Job::of) == Some(job))
        else {
            continue;
        };
        let mut name = entry.model.id.clone();
        if let Some(effort) = &entry.effort {
            name.push_str(&format!(", {}", effort.as_str()));
        }
        let work = match job {
            Job::LookUp => "Reading and searching. No edits.",
            Job::Build => "Edits, tests, commands.",
            Job::Hard => "Design, review, and anything that failed twice.",
        };
        jobs.push(job);
        rows.push((job.as_str(), name, work));
    }
    for (tool, kind, work) in [
        (
            "Image",
            "picture",
            "When the user wants a picture. Do not draw one with code instead.",
        ),
        (
            "Video",
            "clip",
            "When the user wants a clip. It costs money, so one for each request.",
        ),
    ] {
        if tools.iter().any(|name| name == tool) {
            rows.push((kind, format!("{tool} tool"), work));
        }
    }
    if rows.is_empty() {
        return None;
    }
    let wide = rows
        .iter()
        .map(|(_, name, _)| name.chars().count())
        .max()
        .unwrap_or(0);
    let mut section =
        String::from("## Models\n\nThe user chose these. Pick by the work, not by the name.\n\n");
    for (kind, name, work) in &rows {
        section.push_str(&format!("{kind:<8}  {name:<wide$}  {work}\n"));
    }
    if !jobs.is_empty() {
        section.push_str(
            "\nEach agent already runs on the model for its usual work. Set the Agent tool's \
             `model` only to change that:\n",
        );
        if jobs.contains(&Job::Hard) {
            section.push_str(
                "- The same task has failed twice, by you or by an agent: `model: \"hard\"`, with \
                 whichever agent fits.\n",
            );
        }
        let names: Vec<String> = jobs
            .iter()
            .map(|job| format!("`{}`", job.as_str()))
            .collect();
        section.push_str(&format!(
            "- The task is another kind of work than the agent's usual one: that kind ({}).\n",
            names.join(", ")
        ));
    }
    Some(section.trim_end().to_string())
}

/// A failed session operation (the TS methods throw `Error(message)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSessionError(pub String);

impl std::fmt::Display for AgentSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AgentSessionError {}

type Result<T> = std::result::Result<T, AgentSessionError>;

fn err<T>(message: impl Into<String>) -> Result<T> {
    Err(AgentSessionError(message.into()))
}

/// `AgentSessionEvent`: the agent's events plus session-level ones.
// Agent events dominate the stream; boxing them would only add an allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum AgentSessionEvent {
    Agent(AgentEvent),
    QueueUpdate {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    SessionInfoChanged {
        name: Option<String>,
    },
    ThinkingLevelChanged {
        level: ThinkingLevel,
    },
    CompactionStart {
        reason: CompactionReason,
    },
    CompactionEnd {
        reason: CompactionReason,
        result: Option<CompactionResult>,
        aborted: bool,
        will_retry: bool,
        error_message: Option<String>,
    },
    AutoRetryStart {
        attempt: u64,
        max_attempts: u64,
        delay_ms: u64,
        error_message: String,
    },
    AutoRetryEnd {
        success: bool,
        attempt: u64,
        final_error: Option<String>,
    },
    /// The automatically picked model was refused by its provider (no access,
    /// no funds, deprecated, ...): the session switched to `to` (`provider/id`)
    /// and continues.
    ModelFallback {
        from: String,
        to: String,
        error_message: String,
    },
}

/// The TS `CompactionResult` object (`{summary, firstKeptEntryId, tokensBefore,
/// tokensAfter?, details?}`), as RPC `compact` and `compaction_end` carry it.
pub fn compaction_result_json(result: &CompactionResult) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("summary".into(), result.summary.clone().into());
    map.insert(
        "firstKeptEntryId".into(),
        result.first_kept_entry_id.clone().into(),
    );
    map.insert("tokensBefore".into(), result.tokens_before.into());
    if let Some(after) = result.tokens_after {
        map.insert("tokensAfter".into(), after.into());
    }
    if let Some(details) = &result.details {
        map.insert("details".into(), details.clone());
    }
    serde_json::Value::Object(map)
}

impl AgentSessionEvent {
    /// The event as hoocode's `--mode json` / RPC stream prints it
    /// (`JSON.stringify` of the TS `AgentSessionEvent`; `undefined` fields are
    /// left out).
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::{json, Map, Value};
        fn reason(r: &CompactionReason) -> &'static str {
            match r {
                CompactionReason::Manual => "manual",
                CompactionReason::Threshold => "threshold",
                CompactionReason::Overflow => "overflow",
            }
        }
        let object = |pairs: Vec<(&str, Option<Value>)>| {
            let map: Map<String, Value> = pairs
                .into_iter()
                .filter_map(|(k, v)| v.map(|v| (k.to_string(), v)))
                .collect();
            Value::Object(map)
        };
        match self {
            AgentSessionEvent::Agent(event) => event.to_json(),
            AgentSessionEvent::QueueUpdate {
                steering,
                follow_up,
            } => json!({"type": "queue_update", "steering": steering, "followUp": follow_up}),
            AgentSessionEvent::SessionInfoChanged { name } => object(vec![
                ("type", Some("session_info_changed".into())),
                ("name", name.as_deref().map(Value::from)),
            ]),
            AgentSessionEvent::ThinkingLevelChanged { level } => {
                json!({"type": "thinking_level_changed", "level": level.as_str()})
            }
            AgentSessionEvent::CompactionStart { reason: r } => {
                json!({"type": "compaction_start", "reason": reason(r)})
            }
            AgentSessionEvent::CompactionEnd {
                reason: r,
                result,
                aborted,
                will_retry,
                error_message,
            } => object(vec![
                ("type", Some("compaction_end".into())),
                ("reason", Some(reason(r).into())),
                ("result", result.as_ref().map(compaction_result_json)),
                ("aborted", Some((*aborted).into())),
                ("willRetry", Some((*will_retry).into())),
                ("errorMessage", error_message.as_deref().map(Value::from)),
            ]),
            AgentSessionEvent::AutoRetryStart {
                attempt,
                max_attempts,
                delay_ms,
                error_message,
            } => json!({
                "type": "auto_retry_start",
                "attempt": attempt,
                "maxAttempts": max_attempts,
                "delayMs": delay_ms,
                "errorMessage": error_message,
            }),
            AgentSessionEvent::ModelFallback {
                from,
                to,
                error_message,
            } => json!({
                "type": "model_fallback",
                "from": from,
                "to": to,
                "errorMessage": error_message,
            }),
            AgentSessionEvent::AutoRetryEnd {
                success,
                attempt,
                final_error,
            } => object(vec![
                ("type", Some("auto_retry_end".into())),
                ("success", Some((*success).into())),
                ("attempt", Some((*attempt).into())),
                ("finalError", final_error.as_deref().map(Value::from)),
            ]),
        }
    }
}

type SessionListener = Arc<dyn Fn(&AgentSessionEvent) + Send + Sync>;

/// A model to cycle through (`--models`), with an optional pinned thinking level.
pub use hoocode_code_models::ScopedModel;

/// `ModelCycleResult`.
#[derive(Debug, Clone)]
pub struct ModelCycleResult {
    pub model: Model,
    pub thinking_level: ThinkingLevel,
    /// Cycling through `--models` rather than every available model.
    pub is_scoped: bool,
}

/// Direction for the cycle methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CycleDirection {
    #[default]
    Forward,
    Backward,
}

/// `streamingBehavior` / `deliverAs` for a message sent while streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamingBehavior {
    Steer,
    FollowUp,
}

/// `sendCustomMessage`'s `deliverAs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliverAs {
    Steer,
    FollowUp,
    NextTurn,
}

/// `InputSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputSource {
    #[default]
    Interactive,
    Rpc,
    Extension,
}

/// `PromptOptions`.
#[derive(Debug, Clone)]
pub struct PromptOptions {
    /// Expand skill commands, prompt templates and extension commands.
    pub expand_prompt_templates: bool,
    pub images: Vec<ImageContent>,
    /// Required while streaming.
    pub streaming_behavior: Option<StreamingBehavior>,
    pub source: InputSource,
    /// `preflightResult`: told once whether the prompt was accepted (sent,
    /// queued or handled as a command) or rejected before reaching the model.
    /// RPC mode answers the `prompt` command from it.
    pub preflight_result: Option<PreflightResult>,
}

/// Callback for [`PromptOptions::preflight_result`].
#[derive(Clone)]
pub struct PreflightResult(pub Arc<dyn Fn(bool) + Send + Sync>);

impl std::fmt::Debug for PreflightResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreflightResult")
    }
}

/// Reports a prompt's preflight outcome at most once.
struct Preflight {
    callback: Option<PreflightResult>,
    reported: std::sync::atomic::AtomicBool,
}

impl Preflight {
    fn report(&self, success: bool) {
        if !self
            .reported
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            if let Some(callback) = &self.callback {
                (callback.0)(success);
            }
        }
    }
}

impl Default for PromptOptions {
    fn default() -> Self {
        Self {
            expand_prompt_templates: true,
            images: Vec::new(),
            streaming_behavior: None,
            source: InputSource::Interactive,
            preflight_result: None,
        }
    }
}

/// Where a tool in the registry came from (`SourceInfo.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSource {
    Builtin,
    Sdk,
}

/// `ToolInfo`.
#[derive(Debug, Clone)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
    pub source: ToolSource,
    /// `sourceInfo.path` (`<builtin:read>`, `<sdk:name>`).
    pub source_path: String,
}

/// What the built-in tool factory gets (`_buildRuntime`).
pub struct BaseToolsContext<'a> {
    pub cwd: &'a Path,
    pub settings: &'a SettingsManager,
}

/// Builds the built-in tool definitions (`createAllToolDefinitions`).
pub type BaseToolsFactory = Arc<dyn Fn(&BaseToolsContext<'_>) -> Vec<ToolDefinition> + Send + Sync>;

/// The built-in tools: from a factory, or a fixed override whose tools are
/// all active by default (`baseToolsOverride`).
#[derive(Clone)]
pub enum BaseTools {
    Factory(BaseToolsFactory),
    Override(Vec<ToolDefinition>),
}

/// `AgentSessionConfig`.
pub struct AgentSessionConfig {
    pub agent: Arc<Agent>,
    pub session_manager: SessionManager,
    pub settings: Arc<Mutex<SettingsManager>>,
    pub cwd: PathBuf,
    /// Models to cycle through and offer to subagents (`scopedModels`, or
    /// `--models` for the run).
    pub scoped_models: Vec<ResolvedScoped>,
    pub resource_loader: Arc<dyn ResourceLoader>,
    /// SDK tools registered outside extensions.
    pub custom_tools: Vec<ToolDefinition>,
    pub model_registry: Arc<ModelRegistry>,
    /// Stored credentials (auth.json, env, OAuth).
    pub auth: Arc<dyn AuthLookup + Send + Sync>,
    /// Default: [`DEFAULT_ACTIVE_TOOL_NAMES`], or every override tool.
    pub initial_active_tool_names: Option<Vec<String>>,
    /// When set, only these tools are exposed.
    pub allowed_tool_names: Option<Vec<String>>,
    /// Subtracted from whatever is otherwise enabled.
    pub disallowed_tool_names: Option<Vec<String>>,
    pub base_tools: BaseTools,
    pub extensions: Option<Arc<dyn ExtensionHooks>>,
    /// Emitted by [`AgentSession::bind_extensions`]; default `startup`.
    pub session_start_event: Option<SessionStartEvent>,
    /// Session naming (RT-39); default `Off`.
    pub auto_name: AutoNameMode,
}

struct DefinitionEntry {
    definition: ToolDefinition,
    source: ToolSource,
}

/// Whether `Image` or `Video` (by name) has a model it can use now.
pub type MediaReady = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Mutable session state (the TS private fields).
#[derive(Default)]
struct State {
    scoped_models: Vec<ResolvedScoped>,
    steering_messages: Vec<String>,
    follow_up_messages: Vec<String>,
    pending_next_turn_messages: Vec<CustomMessage>,
    pending_bash_messages: Vec<BashExecutionMessage>,
    base_tool_definitions: Vec<ToolDefinition>,
    tool_registry: Vec<AgentTool>,
    /// MCP tools as the attached hub last reported them.
    mcp_tools: Vec<ToolDefinition>,
    mcp_generation: Option<u64>,
    mcp_auto_active: bool,
    /// A subagent session: its MCP tools never include a plugin's (see `set_subagent`).
    subagent: bool,
    /// Plugin tools as the attached plugin source last built them (PL-4).
    plugin_tools: Vec<ToolDefinition>,
    /// Whether `Image` or `Video` has a model (see `set_media_ready`).
    media_ready: Option<MediaReady>,
    /// `Image` and `Video` while they are on and asked for, but have no model.
    media_held: Vec<String>,
    /// Tools an app-server client registered (`ToolOrigin::Client`), see `set_client_tools`.
    client_tools: Vec<ToolDefinition>,
    /// Standing instructions an app-server client gave (`developerInstructions`), see
    /// `set_client_instructions`.
    client_instructions: Option<String>,
    /// The plugin generation the tools above were built from.
    plugin_generation: Option<u64>,
    /// The MCP servers of the plugins the MCP hub was built from (`None`: the source does not
    /// say, so every plugin change builds the hub again).
    plugin_mcp_servers: Option<Vec<PluginServers>>,
    /// Problems the last plugin build found, until the UI takes them.
    plugin_notices: Vec<String>,
    /// Print and rpc wait here, once per new hub, up to `STARTUP_WAIT` for its servers (set by
    /// the entry point: the TUI does not wait).
    wait_for_mcp_startup: bool,
    tool_definitions: Vec<(String, DefinitionEntry)>,
    tool_prompt_snippets: HashMap<String, String>,
    tool_prompt_guidelines: HashMap<String, Vec<String>>,
    base_system_prompt: String,
    runtime_context_dirty: bool,
    last_assistant_message: Option<AssistantMessage>,
    bash_abort: Option<AbortSignal>,
}

struct Inner {
    agent: Arc<Agent>,
    session_manager: Arc<Mutex<SessionManager>>,
    settings: Arc<Mutex<SettingsManager>>,
    cwd: PathBuf,
    resource_loader: Arc<dyn ResourceLoader>,
    extensions: Arc<dyn ExtensionHooks>,
    session_start_event: SessionStartEvent,
    custom_tools: Vec<ToolDefinition>,
    model_registry: Arc<ModelRegistry>,
    auth: Arc<dyn AuthLookup + Send + Sync>,
    allowed_tool_names: Option<HashSet<String>>,
    disallowed_tool_names: Option<HashSet<String>>,
    base_tools: BaseTools,
    state: Mutex<State>,
    listeners: Mutex<Vec<(usize, SessionListener)>>,
    next_listener_id: Mutex<usize>,
    agent_subscription: Mutex<Option<Subscription>>,
    retry: Mutex<RetryState>,
    model_fallback: Mutex<crate::model_fallback::FallbackState>,
    retry_notify: tokio::sync::Notify,
    /// Set once the current run has emitted `agent_end`; the run still holds
    /// its slot until its listeners return (see `prompt_inner`).
    run_ended: std::sync::atomic::AtomicBool,
    auto_name: AutoNameState,
    compaction: Mutex<CompactionState>,
    mcp: Mutex<Option<Arc<McpHub>>>,
    /// Builds the plugin tools and MCP hub again when the plugins change (PL-4).
    plugin_source: Mutex<Option<Arc<dyn PluginSource>>>,
    /// The completion notices of the session's background shell jobs, when it has any.
    job_notices: Mutex<Option<Arc<crate::services::JobNotices>>>,
    /// Tool calls of the last persisted assistant message that have no
    /// persisted result yet.
    unanswered_calls: Mutex<UnansweredCalls>,
}

/// Tracks persisted tool calls without a persisted result, so a shutdown can
/// answer them ([`AgentSession::close_unanswered_tool_calls`]).
#[derive(Default)]
struct UnansweredCalls {
    /// `(tool_call_id, tool_name)` in call order.
    open: Vec<(String, String)>,
    /// Calls answered at shutdown; a late real result for one is not persisted.
    closed: HashSet<String>,
}

/// The result text for a call still open when the session ends.
const SESSION_ENDED_RESULT: &str =
    "Session ended before this call finished; it may still complete in the background";
/// The result text for a call still open when the user stops the turn.
pub(crate) const USER_ABORTED_RESULT: &str =
    "Aborted by the user before this call finished; it may still complete in the background";

/// The session branch as tools see it (`ctx.sessionManager.getBranch()`).
struct BranchView(Arc<Mutex<SessionManager>>);

impl SessionBranch for BranchView {
    fn get_branch(&self) -> Vec<serde_json::Value> {
        let manager = lock(&self.0);
        manager
            .branch(None)
            .into_iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Persists an error result with `text` for each open call; see
/// [`AgentSession::close_unanswered_tool_calls`].
fn answer_unanswered(
    calls: &mut UnansweredCalls,
    manager: &mut SessionManager,
    text: &str,
) -> usize {
    let open = std::mem::take(&mut calls.open);
    calls.closed.extend(open.iter().map(|(id, _)| id.clone()));
    for (tool_call_id, tool_name) in &open {
        manager.append_message(AgentMessage::ToolResult(
            hoocode_ai_types::ToolResultMessage {
                duration_ms: None,
                tool_call_id: tool_call_id.clone(),
                tool_name: tool_name.clone(),
                content: vec![Content::text(text)],
                details: None,
                is_error: true,
                timestamp: hoocode_ai_types::now_ms(),
            },
        ));
    }
    open.len()
}

/// Updates the open calls for a user, assistant or tool-result message about
/// to be persisted. Returns false for a late result of a call already
/// answered at shutdown: each call keeps one result.
fn note_persisted(calls: &mut UnansweredCalls, message: &AgentMessage) -> bool {
    match message {
        AgentMessage::ToolResult(result) => {
            if calls.closed.contains(&result.tool_call_id) {
                return false;
            }
            calls.open.retain(|(id, _)| *id != result.tool_call_id);
        }
        AgentMessage::Assistant(assistant) => track_tool_calls(calls, assistant),
        // A result written after a user message would be an orphan.
        _ => calls.open.clear(),
    }
    true
}

/// A persisted assistant message's tool calls now wait for results; the
/// previous message's calls can no longer be answered in place (a result
/// written after this message would be an orphan). Errored and aborted
/// responses never run their calls and replay drops them, so they open nothing.
fn track_tool_calls(calls: &mut UnansweredCalls, assistant: &AssistantMessage) {
    use hoocode_ai_types::StopReason;
    if matches!(
        assistant.stop_reason,
        StopReason::Error | StopReason::Aborted
    ) {
        calls.open.clear();
        return;
    }
    calls.open = assistant
        .content
        .iter()
        .filter_map(|block| match block {
            Content::ToolCall(call) => Some((call.id.clone(), call.name.clone())),
            _ => None,
        })
        .collect();
}

/// The agent's model, unless it is agent-core's "no model" placeholder.
fn real_model(model: &Model) -> Option<&Model> {
    let placeholder =
        model.id == "unknown" && model.provider == "unknown" && model.api == "unknown";
    (!placeholder).then_some(model)
}

pub(crate) fn thinking_level_str(level: &ThinkingLevel) -> &'static str {
    ThinkingLevelSetting::from(level.clone()).as_str()
}

fn user_text(message: &UserMessage) -> String {
    stats::extract_user_message_text(&message.content)
}

fn user_content(text: &str, images: &[ImageContent]) -> UserContent {
    let mut content = vec![Content::Text(TextContent {
        text: text.to_string(),
        text_signature: None,
    })];
    content.extend(images.iter().cloned().map(Content::Image));
    content.into()
}

fn user_message(text: &str, images: &[ImageContent]) -> AgentMessage {
    AgentMessage::User(UserMessage {
        content: user_content(text, images),
        timestamp: hoocode_ai_types::now_ms(),
    })
}

/// `_normalizePromptSnippet`: one line, collapsed whitespace.
fn normalize_prompt_snippet(text: Option<&str>) -> Option<String> {
    let one_line = text?.split_whitespace().collect::<Vec<_>>().join(" ");
    (!one_line.is_empty()).then_some(one_line)
}

/// `_normalizePromptGuidelines`: trimmed, non-empty, first occurrence kept.
fn normalize_prompt_guidelines(guidelines: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    guidelines
        .iter()
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty() && seen.insert(g.clone()))
        .collect()
}

fn to_agent_queue_mode(mode: QueueMode) -> AgentQueueMode {
    match mode {
        QueueMode::All => AgentQueueMode::All,
        QueueMode::OneAtATime => AgentQueueMode::OneAtATime,
    }
}

fn from_agent_queue_mode(mode: AgentQueueMode) -> QueueMode {
    match mode {
        AgentQueueMode::All => QueueMode::All,
        AgentQueueMode::OneAtATime => QueueMode::OneAtATime,
    }
}

/// `AgentSession`. Cheap to clone; clones share the session.
#[derive(Clone)]
pub struct AgentSession {
    inner: Arc<Inner>,
}

/// Handle from [`AgentSession::subscribe`]; dropping it unsubscribes.
pub struct SessionSubscription {
    id: usize,
    inner: Weak<Inner>,
}

impl Drop for SessionSubscription {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            lock(&inner.listeners).retain(|(id, _)| *id != self.id);
        }
    }
}

impl AgentSession {
    pub fn new(config: AgentSessionConfig) -> Self {
        let inner = Arc::new(Inner {
            agent: config.agent,
            session_manager: Arc::new(Mutex::new(config.session_manager)),
            settings: config.settings,
            cwd: config.cwd,
            resource_loader: config.resource_loader,
            extensions: config.extensions.unwrap_or_else(|| Arc::new(NoExtensions)),
            session_start_event: config
                .session_start_event
                .unwrap_or_else(SessionStartEvent::startup),
            custom_tools: config.custom_tools,
            model_registry: config.model_registry,
            auth: config.auth,
            allowed_tool_names: config
                .allowed_tool_names
                .map(|names| names.into_iter().collect()),
            disallowed_tool_names: config
                .disallowed_tool_names
                .filter(|names| !names.is_empty())
                .map(|names| names.into_iter().collect()),
            base_tools: config.base_tools,
            state: Mutex::new(State {
                scoped_models: config.scoped_models,
                ..Default::default()
            }),
            listeners: Mutex::new(Vec::new()),
            next_listener_id: Mutex::new(1),
            agent_subscription: Mutex::new(None),
            retry: Mutex::new(RetryState::default()),
            model_fallback: Mutex::new(Default::default()),
            retry_notify: tokio::sync::Notify::new(),
            run_ended: std::sync::atomic::AtomicBool::new(false),
            auto_name: AutoNameState::new(config.auto_name),
            compaction: Mutex::new(CompactionState::default()),
            mcp: Mutex::new(None),
            plugin_source: Mutex::new(None),
            job_notices: Mutex::new(None),
            unanswered_calls: Mutex::new(UnansweredCalls::default()),
        });
        let session = Self { inner };
        session.connect_to_agent();

        // Hand the loop a fresh system prompt and tool list between turns when
        // they changed mid-run (keeps the loop's messages).
        let weak = Arc::downgrade(&session.inner);
        session
            .inner
            .agent
            .set_prepare_next_turn(Some(Arc::new(move |turn, _signal| {
                let Some(inner) = weak.upgrade() else {
                    return Ok(None);
                };
                // Servers that finished connecting since the last turn join it now
                // (docs/design/mcp.md: tool-list changes apply at the next turn).
                let session = AgentSession {
                    inner: inner.clone(),
                };
                session.refresh_plugins();
                session.sync_mcp_tools();
                if !std::mem::take(&mut lock(&inner.state).runtime_context_dirty) {
                    return Ok(None);
                }
                let (system_prompt, tools) = inner
                    .agent
                    .with_state(|s| (s.system_prompt.clone(), s.tools.clone()));
                Ok(Some(AgentLoopTurnUpdate {
                    context: Some(AgentContext {
                        system_prompt,
                        messages: turn.context.messages,
                        tools,
                    }),
                    model: None,
                    thinking_level: None,
                }))
            })));

        session.build_runtime(config.initial_active_tool_names, true);
        session
    }

    // ------------------------------------------------------------------
    // Event subscription
    // ------------------------------------------------------------------

    pub(crate) fn model_fallback_state(
        &self,
    ) -> MutexGuard<'_, crate::model_fallback::FallbackState> {
        lock(&self.inner.model_fallback)
    }

    pub(crate) fn retry_state(&self) -> MutexGuard<'_, RetryState> {
        lock(&self.inner.retry)
    }

    pub(crate) fn retry_notify(&self) -> &tokio::sync::Notify {
        &self.inner.retry_notify
    }

    pub(crate) fn compaction_state(&self) -> MutexGuard<'_, CompactionState> {
        lock(&self.inner.compaction)
    }

    pub(crate) fn auth(&self) -> &Arc<dyn AuthLookup + Send + Sync> {
        &self.inner.auth
    }

    /// Run session work in the background (the TS event queue's async tail).
    pub(crate) fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(future);
            }
            Err(_) => {
                // No runtime (a synchronous caller): run it to completion on its
                // own thread, and wait for it.
                let thread = hoocode_runtime::spawn_isolated("hoocode-session-task", future)
                    .expect("failed to start a thread");
                let _ = thread.join();
            }
        }
    }

    pub(crate) fn connect_to_agent(&self) {
        let mut slot = lock(&self.inner.agent_subscription);
        if slot.is_some() {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        *slot = Some(self.inner.agent.subscribe(move |event, _signal| {
            if let Some(inner) = weak.upgrade() {
                AgentSession { inner }.process_agent_event(event);
            }
        }));
    }

    pub(crate) fn disconnect_from_agent(&self) {
        lock(&self.inner.agent_subscription).take();
    }

    pub(crate) fn emit(&self, event: AgentSessionEvent) {
        let listeners: Vec<SessionListener> = lock(&self.inner.listeners)
            .iter()
            .map(|(_, l)| l.clone())
            .collect();
        for listener in listeners {
            listener(&event);
        }
    }

    fn emit_queue_update(&self) {
        let (steering, follow_up) = {
            let state = lock(&self.inner.state);
            (
                state.steering_messages.clone(),
                state.follow_up_messages.clone(),
            )
        };
        self.emit(AgentSessionEvent::QueueUpdate {
            steering,
            follow_up,
        });
    }

    /// `_processAgentEvent`, run synchronously as the agent emits; the
    /// `agent_end` tail (retry backoff, compaction) runs in the background.
    pub(crate) fn process_agent_event(&self, event: &AgentEvent) {
        match event {
            AgentEvent::AgentStart => self.inner.run_ended.store(false, Ordering::SeqCst),
            AgentEvent::AgentEnd { .. } => self.inner.run_ended.store(true, Ordering::SeqCst),
            _ => {}
        }
        if let AgentEvent::AgentEnd { messages } = event {
            self.arm_retry_for_agent_end(messages);
        }
        // A queued user message leaves its queue before listeners see it start.
        if let AgentEvent::MessageStart {
            message: AgentMessage::User(user),
        } = event
        {
            self.reset_overflow_recovery();
            let text = user_text(user);
            if !text.is_empty() {
                let removed = {
                    let mut state = lock(&self.inner.state);
                    if let Some(i) = state.steering_messages.iter().position(|m| *m == text) {
                        state.steering_messages.remove(i);
                        true
                    } else if let Some(i) = state.follow_up_messages.iter().position(|m| *m == text)
                    {
                        state.follow_up_messages.remove(i);
                        true
                    } else {
                        false
                    }
                };
                if removed {
                    self.emit_queue_update();
                }
            }
        }

        self.emit(AgentSessionEvent::Agent(event.clone()));

        if let AgentEvent::MessageEnd { message } = event {
            {
                let mut manager = lock(&self.inner.session_manager);
                match message {
                    AgentMessage::Custom(custom) => {
                        manager.append_custom_message(
                            custom.custom_type.clone(),
                            custom.content.clone(),
                            custom.display,
                            custom.details.clone(),
                        );
                    }
                    AgentMessage::User(_)
                    | AgentMessage::Assistant(_)
                    | AgentMessage::ToolResult(_) => {
                        let persist =
                            note_persisted(&mut lock(&self.inner.unanswered_calls), message);
                        if persist {
                            manager.append_message(message.clone());
                        }
                    }
                    // bashExecution, compactionSummary, branchSummary are persisted elsewhere.
                    _ => {}
                }
            }
            if let AgentMessage::Assistant(assistant) = message {
                lock(&self.inner.state).last_assistant_message = Some(assistant.clone());
                if assistant.stop_reason != hoocode_ai_types::StopReason::Error {
                    self.reset_overflow_recovery();
                    // A successful response clears any prior provider-exhaustion
                    // flag so subagent dispatch is unblocked once it recovers.
                    if let Some(model) = self.model() {
                        crate::provider_health::clear_provider_exhaustion(&model.provider);
                    }
                    if assistant.stop_reason == hoocode_ai_types::StopReason::Aborted {
                        self.on_aborted_assistant_response();
                    } else {
                        self.on_successful_assistant_response();
                        self.on_model_answered();
                    }
                }
            }
        }

        if let AgentEvent::AgentEnd { .. } = event {
            // Turn end: the turn's entries are queued; wait for them to reach
            // the OS in the background, bounded by the flush deadline.
            let ticket = lock(&self.inner.session_manager).flush_ticket();
            self.spawn(async move {
                let _ = ticket.wait(SESSION_FLUSH_DEADLINE).await;
            });
            self.schedule_auto_name_after_first_run();
            let last = lock(&self.inner.state).last_assistant_message.take();
            if let Some(message) = last {
                let session = self.clone();
                self.spawn(async move { session.after_agent_end(message).await });
            }
        }
    }

    /// The `agent_end` tail: retry a transient error, else check compaction.
    async fn after_agent_end(&self, message: AssistantMessage) {
        // An automatically picked model the provider refuses: switch to the
        // next default and continue (the retry wait stays armed). Checked
        // before the retry: retrying a refused model only delays the switch,
        // and a retry that gives up (or is disabled) releases the prompt's
        // wait before the switched model has answered.
        if self.try_model_fallback(&message) {
            return;
        }
        let model = self.model();
        if crate::retry::is_retryable_error(&message, model.as_ref()) {
            if self.handle_retryable_error(&message).await {
                return;
            }
            // Retries exhausted/disabled and a quota or rate-limit error
            // persists: flag the provider so subagent dispatch skips pointless
            // spawns (subagents inherit it). Self-expires; cleared on success.
            if let Some(model) = &model {
                if crate::provider_health::is_provider_quota_error(message.error_message.as_deref())
                {
                    crate::provider_health::mark_provider_exhausted(
                        &model.provider,
                        message.error_message.as_deref().unwrap_or("provider error"),
                    );
                }
            }
        }
        // A streak that ends on an error it does not retry is over, failed.
        self.on_unretried_error(&message);
        self.resolve_retry();
        self.check_compaction(&message, true).await;
    }

    /// Subscribe to session events. Persistence is internal (messages are
    /// saved on `message_end`). Dropping the handle unsubscribes.
    pub fn subscribe<F>(&self, listener: F) -> SessionSubscription
    where
        F: Fn(&AgentSessionEvent) + Send + Sync + 'static,
    {
        let id = {
            let mut next = lock(&self.inner.next_listener_id);
            let id = *next;
            *next += 1;
            id
        };
        lock(&self.inner.listeners).push((id, Arc::new(listener)));
        SessionSubscription {
            id,
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// `dispose()`: flush, close MCP, then release. Each part has its own
    /// deadline here so the ordered shutdown can time them one by one.
    pub fn dispose(&self) {
        self.flush_for_shutdown(SESSION_FLUSH_DEADLINE);
        // The queued writes are on disk; hand the session file to whoever
        // resumes it next (SA-12). Clones of the manager may outlive this.
        lock(&self.inner.session_manager).release_session_file();
        self.close_mcp(SHUTDOWN_WAIT);
        self.release();
    }

    /// Shutdown step: answer the tool calls still open, then write out queued
    /// session entries, waiting at most `deadline`.
    pub fn flush_for_shutdown(&self, deadline: Duration) {
        self.close_unanswered_tool_calls();
        let ticket = lock(&self.inner.session_manager).flush_ticket();
        let _ = ticket.wait_blocking(deadline);
    }

    /// Shutdown step: stop the MCP servers, waiting at most `deadline`. The
    /// hub is taken, so a second call does nothing.
    pub fn close_mcp(&self, deadline: Duration) {
        if let Some(hub) = lock(&self.inner.mcp).take() {
            hub.shutdown_within(deadline);
        }
    }

    /// Shutdown step: drop listeners, disconnect from the agent and release the
    /// session's provider resources.
    pub fn release(&self) {
        // Nobody would read what this session's agents report after it is gone.
        self.inner.agent.abort_background();
        self.disconnect_from_agent();
        lock(&self.inner.listeners).clear();
        let _ = hoocode_ai_registry::session_resources::cleanup_session_resources(Some(
            &self.session_id(),
        ));
    }

    // ------------------------------------------------------------------
    // Read-only state
    // ------------------------------------------------------------------

    pub fn agent(&self) -> &Arc<Agent> {
        &self.inner.agent
    }

    /// `extensionRunner`: the extension hooks this session emits to.
    pub fn extensions(&self) -> &Arc<dyn ExtensionHooks> {
        &self.inner.extensions
    }

    /// `reload()`: re-read settings and resources and rebuild the tool
    /// registry and system prompt, keeping the active tools. (The
    /// `session_start` reload event needs extension bindings, 12.3.)
    pub async fn reload(&self) {
        if self.inner.extensions.has_handlers("session_shutdown") {
            self.inner
                .extensions
                .emit_session_event(SessionEvent::Shutdown {
                    reason: crate::hooks::SessionShutdownReason::Reload,
                    target_session_file: None,
                })
                .await;
        }
        self.settings().reload();
        // The plugin tools carry their `pluginConfig` values from when they were built, so the
        // re-read settings reach them only by building them again, even when the plugin set
        // itself did not change. The MCP hub is still built again only when its servers changed
        // or one of them failed.
        let hub_outdated = self.mcp().is_some_and(|hub| hub.is_outdated());
        {
            let mut state = lock(&self.inner.state);
            state.plugin_generation = None;
            if hub_outdated {
                state.plugin_mcp_servers = None;
            }
        }
        self.refresh_plugins();
        self.inner.resource_loader.reload();
        self.build_runtime(Some(self.get_active_tool_names()), true);
        // `session_start` with reason `reload`: handlers re-read their state
        // (the mode system re-resolves the mode and its tool filter).
        if self.inner.extensions.has_handlers("session_start") {
            let result = self
                .inner
                .extensions
                .emit_session_event(SessionEvent::Start(SessionStartEvent {
                    reason: crate::hooks::SessionStartReason::Reload,
                    previous_session_file: None,
                }))
                .await;
            if let Some(tools) = result.active_tools {
                self.set_active_tools_by_name(&tools);
            }
        }
    }

    /// `bindExtensions()`: emit this session's `session_start` event (UI and
    /// command bindings arrive with the extension runtime, 12.3).
    pub async fn bind_extensions(&self) {
        self.inner
            .extensions
            .emit_session_event(SessionEvent::Start(self.inner.session_start_event.clone()))
            .await;
    }

    /// The session manager (hold the guard briefly).
    pub fn session_manager(&self) -> MutexGuard<'_, SessionManager> {
        lock(&self.inner.session_manager)
    }

    /// The settings manager (hold the guard briefly).
    pub fn settings(&self) -> MutexGuard<'_, SettingsManager> {
        lock(&self.inner.settings)
    }

    pub fn model_registry(&self) -> &Arc<ModelRegistry> {
        &self.inner.model_registry
    }

    /// `modelRegistry.getAvailable()`: models with configured auth.
    pub fn get_available_models(&self) -> Vec<Model> {
        self.inner
            .model_registry
            .get_available(self.inner.auth.as_ref())
            .into_iter()
            .cloned()
            .collect()
    }

    /// [`Self::get_available_models`] and the image- and video-only models too.
    pub fn get_available_models_with_media(&self) -> Vec<Model> {
        self.inner
            .model_registry
            .get_available_with_media(self.inner.auth.as_ref())
            .into_iter()
            .cloned()
            .collect()
    }

    /// `usesAnthropicSubscriptionAuth` (model-controller.ts): whether `model`
    /// bills through Anthropic subscription auth (extra usage), unless
    /// `warnings.anthropicExtraUsage` is off.
    pub fn uses_anthropic_subscription_auth(&self, model: &Model) -> bool {
        if self.settings().warnings().anthropic_extra_usage == Some(false) {
            return false;
        }
        if model.provider != "anthropic" {
            return false;
        }
        if self.inner.auth.is_oauth("anthropic") {
            return true;
        }
        // Lookup failures are ignored: this only decides a warning.
        self.inner
            .model_registry
            .get_api_key_and_headers(model, self.inner.auth.as_ref())
            .ok()
            .and_then(|auth| auth.api_key)
            .is_some_and(|key| key.starts_with("sk-ant-oat"))
    }

    pub fn cwd(&self) -> &Path {
        &self.inner.cwd
    }

    /// The current model; `None` when none is selected.
    pub fn model(&self) -> Option<Model> {
        self.inner
            .agent
            .with_state(|s| real_model(&s.model).cloned())
    }

    pub fn thinking_level(&self) -> ThinkingLevel {
        self.inner.agent.with_state(|s| s.thinking_level.clone())
    }

    /// Hands the session the notices of its background shell jobs
    /// ([`create_agent_session`](crate::services::create_agent_session) does).
    pub fn set_job_notices(&self, notices: Arc<crate::services::JobNotices>) {
        *lock(&self.inner.job_notices) = Some(notices);
    }

    /// Whether finished background shell jobs are worth waking an idle agent
    /// for. The caller sends [`JOB_WAKE_MESSAGE`](crate::JOB_WAKE_MESSAGE)
    /// as a prompt, only when the agent is idle; that prompt's model call
    /// carries the notices, so nothing is taken here and a wake that fails
    /// before a model call loses none. While a turn runs the notices ride on
    /// the next model call as before. Only the interactive app calls it.
    pub fn job_wake_pending(&self) -> bool {
        lock(&self.inner.job_notices)
            .clone()
            .is_some_and(|notices| notices.wake_pending())
    }

    pub fn is_streaming(&self) -> bool {
        self.inner.agent.with_state(|s| s.is_streaming)
    }

    /// `resourceLoader`: skills, prompt templates and context files in use.
    pub fn resource_loader(&self) -> &Arc<dyn ResourceLoader> {
        &self.inner.resource_loader
    }

    /// The effective system prompt.
    pub fn system_prompt(&self) -> String {
        self.inner.agent.with_state(|s| s.system_prompt.clone())
    }

    /// All messages, including bash executions and custom messages.
    pub fn messages(&self) -> Vec<AgentMessage> {
        self.inner.agent.with_state(|s| s.messages.clone())
    }

    /// Names of the tools set on the agent, in order.
    pub fn get_active_tool_names(&self) -> Vec<String> {
        self.inner
            .agent
            .with_state(|s| s.tools.iter().map(|t| t.name.clone()).collect())
    }

    /// `getAllTools()`: every configured tool with its source.
    pub fn get_all_tools(&self) -> Vec<ToolInfo> {
        lock(&self.inner.state)
            .tool_definitions
            .iter()
            .map(|(name, entry)| ToolInfo {
                name: entry.definition.name.clone(),
                description: entry.definition.description.clone(),
                parameters: entry.definition.parameters.clone(),
                source: entry.source,
                source_path: match entry.source {
                    ToolSource::Builtin => format!("<builtin:{name}>"),
                    ToolSource::Sdk => format!("<sdk:{name}>"),
                },
            })
            .collect()
    }

    pub fn get_tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        lock(&self.inner.state)
            .tool_definitions
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, entry)| entry.definition.clone())
    }

    pub fn steering_mode(&self) -> QueueMode {
        from_agent_queue_mode(self.inner.agent.steering_mode())
    }

    pub fn follow_up_mode(&self) -> QueueMode {
        from_agent_queue_mode(self.inner.agent.follow_up_mode())
    }

    /// The session file, or `None` when sessions are not persisted.
    pub fn session_file(&self) -> Option<PathBuf> {
        self.session_manager().session_file().map(Path::to_path_buf)
    }

    /// Whether `path` is this session's file and this session writes it (it
    /// holds the file lock). Resuming such a file is a no-op.
    pub fn owns_session_file(&self, path: &Path) -> bool {
        let manager = self.session_manager();
        !manager.is_read_only()
            && manager
                .session_file()
                .is_some_and(|file| same_file(file, path))
    }

    pub fn session_id(&self) -> String {
        self.session_manager().session_id().to_string()
    }

    pub fn session_name(&self) -> Option<String> {
        self.session_manager().session_name()
    }

    /// The chosen name, else the auto-assigned slug.
    pub fn display_name(&self) -> String {
        self.session_manager().display_name()
    }

    /// The colour slot (1-6), chosen or auto-assigned.
    pub fn session_color_slot(&self) -> u8 {
        self.session_manager().session_color_slot()
    }

    /// The scoped models as `(model, effort)` pairs, for pickers.
    pub fn scoped_models(&self) -> Vec<ScopedModel> {
        lock(&self.inner.state)
            .scoped_models
            .iter()
            .map(|s| ScopedModel {
                model: s.model.clone(),
                thinking_level: s.effort.clone(),
            })
            .collect()
    }

    /// The scope as resolved entries: each model with its kind of work and effort.
    pub fn resolved_scoped_models(&self) -> Vec<ResolvedScoped> {
        lock(&self.inner.state).scoped_models.clone()
    }

    /// The session naming state (RT-39).
    pub(crate) fn auto_name_state(&self) -> &AutoNameState {
        &self.inner.auto_name
    }

    /// Replaces the scope with plain models, each with an optional effort and
    /// no category or alias.
    pub fn set_scoped_models(&self, scoped_models: Vec<ScopedModel>) {
        let resolved = scoped_models
            .into_iter()
            .map(|s| ResolvedScoped {
                model: s.model,
                alias: None,
                category: None,
                effort: s.thinking_level,
            })
            .collect();
        self.set_resolved_scoped_models(resolved);
    }

    /// Replaces the scope with resolved `scopedModels` entries (aliases and
    /// categories kept). The system prompt is rebuilt to list them.
    pub fn set_resolved_scoped_models(&self, scoped_models: Vec<ResolvedScoped>) {
        lock(&self.inner.state).scoped_models = scoped_models;
        let active = self.get_active_tool_names();
        self.set_active_tools_by_name(&active);
    }

    // ------------------------------------------------------------------
    // Tools and system prompt
    // ------------------------------------------------------------------

    fn is_allowed_tool(&self, name: &str, origin: &ToolOrigin) -> bool {
        self.inner
            .allowed_tool_names
            .as_ref()
            .is_none_or(|allowed| tool_listed(allowed, name, origin))
            && !self
                .inner
                .disallowed_tool_names
                .as_ref()
                .is_some_and(|denied| tool_listed(denied, name, origin))
    }

    /// The origin of the session's tool called `name`. A name the session does not know (a
    /// tool that is gone) has the built-in origin, so no plugin or MCP selector takes it.
    fn origin_of(&self, name: &str) -> ToolOrigin {
        let state = lock(&self.inner.state);
        state
            .base_tool_definitions
            .iter()
            .chain(self.inner.custom_tools.iter())
            .chain(state.client_tools.iter())
            .chain(state.plugin_tools.iter())
            .chain(state.mcp_tools.iter())
            .find(|d| d.name == name)
            .map_or(ToolOrigin::BuiltIn, |d| d.origin.clone())
    }

    /// The `--tools` entries that are bare names matching no tool this session has, sorted. An
    /// `mcp__` name is left out: its MCP server may still start. Read it once the session's tools
    /// are built (plugin tools attach during the build), so a name that matches nothing warns at
    /// spawn instead of allowing nothing silently.
    pub fn unmatched_tool_names(&self) -> Vec<String> {
        self.unmatched_in(self.inner.allowed_tool_names.as_ref())
    }

    /// The `--disallowed-tools` entries that are bare names matching no tool this session has,
    /// sorted: a deny that names nothing denies nothing. Same rules as
    /// [`unmatched_tool_names`](Self::unmatched_tool_names).
    pub fn unmatched_denied_tool_names(&self) -> Vec<String> {
        self.unmatched_in(self.inner.disallowed_tool_names.as_ref())
    }

    fn unmatched_in(&self, list: Option<&HashSet<String>>) -> Vec<String> {
        let Some(list) = list else {
            return Vec::new();
        };
        let state = lock(&self.inner.state);
        let known: Vec<&str> = state
            .base_tool_definitions
            .iter()
            .chain(self.inner.custom_tools.iter())
            .chain(state.client_tools.iter())
            .chain(state.plugin_tools.iter())
            .chain(state.mcp_tools.iter())
            .map(|d| d.name.as_str())
            .collect();
        let mut out: Vec<String> = list
            .iter()
            .filter_map(|entry| match ToolSelector::parse(entry) {
                Ok(ToolSelector::Name(name))
                    if !name.starts_with("mcp__")
                        && !known
                            .iter()
                            .any(|k| hoocode_agent_types::same_tool(k, &name)) =>
                {
                    Some(name)
                }
                _ => None,
            })
            .collect();
        out.sort();
        out
    }

    fn tool_context_factory(&self) -> ToolContextFactory {
        let weak = Arc::downgrade(&self.inner);
        let branch: Arc<dyn SessionBranch> =
            Arc::new(BranchView(self.inner.session_manager.clone()));
        Arc::new(move || {
            let inner = weak.upgrade();
            ToolContext {
                model: inner
                    .as_ref()
                    .and_then(|inner| inner.agent.with_state(|s| real_model(&s.model).cloned())),
                session_manager: Some(branch.clone()),
                cwd: inner.as_ref().map(|inner| inner.cwd.clone()),
                available_models: inner
                    .as_ref()
                    .map(|inner| {
                        inner
                            .model_registry
                            .get_available(inner.auth.as_ref())
                            .into_iter()
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
                session_file: inner.as_ref().and_then(|inner| {
                    lock(&inner.session_manager)
                        .session_file()
                        .map(Path::to_path_buf)
                }),
            }
        })
    }

    /// `_buildRuntime`: build the built-in tools, then the registry.
    fn build_runtime(&self, active_tool_names: Option<Vec<String>>, include_all_custom: bool) {
        let (base, default_active): (Vec<ToolDefinition>, Vec<String>) =
            match &self.inner.base_tools {
                BaseTools::Override(tools) => (
                    tools.clone(),
                    tools.iter().map(|t| t.name.clone()).collect(),
                ),
                BaseTools::Factory(factory) => {
                    let settings = lock(&self.inner.settings);
                    (
                        factory(&BaseToolsContext {
                            cwd: &self.inner.cwd,
                            settings: &settings,
                        }),
                        DEFAULT_ACTIVE_TOOL_NAMES.map(String::from).to_vec(),
                    )
                }
            };
        lock(&self.inner.state).base_tool_definitions = base;
        self.refresh_tool_registry(
            Some(active_tool_names.unwrap_or(default_active)),
            include_all_custom,
        );
    }

    /// `_refreshToolRegistry`.
    fn refresh_tool_registry(
        &self,
        active_tool_names: Option<Vec<String>>,
        include_all_custom: bool,
    ) {
        let previous_registry_names: HashSet<String> = lock(&self.inner.state)
            .tool_registry
            .iter()
            .map(|t| t.name.clone())
            .collect();
        let previous_active = self.get_active_tool_names();

        let mcp_tools = lock(&self.inner.state).mcp_tools.clone();
        let mcp_names: HashSet<String> = mcp_tools.iter().map(|t| t.name.clone()).collect();
        let plugin_tools = lock(&self.inner.state).plugin_tools.clone();
        let client_tools = lock(&self.inner.state).client_tools.clone();
        let client_names: HashSet<String> = client_tools.iter().map(|t| t.name.clone()).collect();
        let settings = self.inner.settings.clone();
        let limits: Arc<dyn Fn() -> TruncationOptions + Send + Sync> = Arc::new(move || {
            let settings = lock(&settings);
            TruncationOptions {
                max_lines: Some(settings.tool_output_max_lines() as usize),
                max_bytes: Some(settings.tool_output_max_bytes() as usize),
            }
        });
        let custom: Vec<ToolDefinition> = self
            .inner
            .custom_tools
            .iter()
            .chain(client_tools.iter())
            .chain(plugin_tools.iter())
            .chain(mcp_tools.iter())
            .filter(|d| self.is_allowed_tool(&d.name, &d.origin))
            .map(|d| crate::output_cap::capped(d.clone(), limits.clone()))
            .collect();
        let builtins: Vec<ToolDefinition> = lock(&self.inner.state)
            .base_tool_definitions
            .iter()
            .filter(|d| self.is_allowed_tool(&d.name, &d.origin))
            .cloned()
            .collect();

        // Definitions keyed by name. Built-ins come first and a name is never replaced: the
        // loaders keep a plugin or MCP tool from taking a taken name and say so (see
        // `tool_names_taken` and `sync_mcp_tools`), so a later entry here is a duplicate to skip.
        let mut definitions: Vec<(String, DefinitionEntry)> = Vec::new();
        for (definition, source) in builtins
            .iter()
            .map(|d| (d, ToolSource::Builtin))
            .chain(custom.iter().map(|d| (d, ToolSource::Sdk)))
        {
            if definitions
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&definition.name))
            {
                continue;
            }
            definitions.push((
                definition.name.clone(),
                DefinitionEntry {
                    definition: definition.clone(),
                    source,
                },
            ));
        }
        let snippets: HashMap<String, String> = definitions
            .iter()
            .filter_map(|(name, e)| {
                normalize_prompt_snippet(e.definition.prompt_snippet.as_deref())
                    .map(|s| (name.clone(), s))
            })
            .collect();
        let guidelines: HashMap<String, Vec<String>> = definitions
            .iter()
            .filter_map(|(name, e)| {
                let g = normalize_prompt_guidelines(&e.definition.prompt_guidelines);
                (!g.is_empty()).then(|| (name.clone(), g))
            })
            .collect();

        let ctx = self.tool_context_factory();
        // MCP and client tools carry their JSON schema as is (not TypeBox).
        let wrapped_custom: Vec<AgentTool> = wrap_tool_definitions(custom, Some(ctx.clone()))
            .into_iter()
            .map(|tool| {
                if mcp_names.contains(&tool.name) || client_names.contains(&tool.name) {
                    AgentTool {
                        plain_json_schema: true,
                        ..tool
                    }
                } else {
                    tool
                }
            })
            .collect();
        let wrapped_builtin = wrap_tool_definitions(builtins, Some(ctx));
        let mut registry: Vec<AgentTool> = Vec::new();
        // Built-ins first; a later tool of a taken name is a duplicate and is skipped, as in the
        // definitions loop above.
        for tool in wrapped_builtin
            .into_iter()
            .chain(wrapped_custom.iter().cloned())
        {
            if registry.iter().any(|t| t.name == tool.name) {
                continue;
            }
            registry.push(tool);
        }

        let mut next_active: Vec<String> = active_tool_names
            .clone()
            .unwrap_or(previous_active)
            .into_iter()
            .filter(|name| self.is_allowed_tool(name, &self.origin_of(name)))
            .collect();
        if let Some(allowed) = &self.inner.allowed_tool_names {
            next_active.extend(
                registry
                    .iter()
                    .filter(|t| tool_listed(allowed, &t.name, &self.origin_of(&t.name)))
                    .map(|t| t.name.clone()),
            );
        } else if include_all_custom {
            next_active.extend(wrapped_custom.iter().map(|t| t.name.clone()));
        } else if active_tool_names.is_none() {
            next_active.extend(
                registry
                    .iter()
                    .filter(|t| !previous_registry_names.contains(&t.name))
                    .map(|t| t.name.clone()),
            );
        }
        let mut seen = HashSet::new();
        next_active.retain(|name| seen.insert(name.clone()));

        {
            let mut state = lock(&self.inner.state);
            state.tool_definitions = definitions;
            state.tool_prompt_snippets = snippets;
            state.tool_prompt_guidelines = guidelines;
            state.tool_registry = registry;
        }
        self.set_active_tools_by_name(&next_active);
    }

    /// Activate registry tools by name (unknown names are ignored) and rebuild
    /// the system prompt. Takes effect on the next turn.
    ///
    /// Every activation passes here, so this is where the built-in `Image` and `Video`
    /// tools stay out while `enableImage` / `enableVideo` is off (they are then in neither
    /// the schema nor the prompt). One that is on but has no model to work with stays out too,
    /// and joins when a login brings one (see [`set_media_ready`](Self::set_media_ready)). This
    /// takes the settings lock: a caller must not hold it.
    pub fn set_active_tools_by_name(&self, tool_names: &[String]) {
        let (image_on, video_on) = {
            let settings = lock(&self.inner.settings);
            (settings.enable_image(), settings.enable_video())
        };
        let (ready, waiting) = {
            let state = lock(&self.inner.state);
            (state.media_ready.clone(), state.media_held.clone())
        };
        // A caller that passes the active names on leaves out a tool that waits for a model: it
        // keeps waiting.
        let asked = |name: &str| tool_names.iter().chain(&waiting).any(|n| n == name);
        let no_model = |name: &str| ready.as_ref().is_some_and(|ready| !ready(name));
        let held: Vec<String> = [(IMAGE_TOOL, image_on), (VIDEO_TOOL, video_on)]
            .into_iter()
            .filter(|(name, on)| *on && asked(name) && no_model(name))
            .map(|(name, _)| name.to_owned())
            .collect();
        let image_on = image_on && !held.iter().any(|n| n == IMAGE_TOOL);
        let video_on = video_on && !held.iter().any(|n| n == VIDEO_TOOL);
        lock(&self.inner.state).media_held = held;
        let (tools, valid_names): (Vec<AgentTool>, Vec<String>) = {
            let state = lock(&self.inner.state);
            tool_names
                .iter()
                .filter_map(|name| {
                    state
                        .tool_registry
                        .iter()
                        .find(|t| t.name == *name)
                        .filter(|t| image_on || !is_builtin(IMAGE_TOOL, &t.name, &t.origin))
                        .filter(|t| video_on || !is_builtin(VIDEO_TOOL, &t.name, &t.origin))
                        .map(|t| (t.clone(), name.clone()))
                })
                .unzip()
        };
        self.inner.agent.set_tools(tools);
        let prompt = self.rebuild_system_prompt(&valid_names);
        lock(&self.inner.state).base_system_prompt = prompt.clone();
        self.inner.agent.set_system_prompt(prompt);
        lock(&self.inner.state).runtime_context_dirty = true;
    }

    /// Tells the session how to know whether `Image` or `Video` (by name) has a model it can use.
    /// Without this, a tool that is on is always active.
    pub fn set_media_ready(&self, ready: MediaReady) {
        lock(&self.inner.state).media_ready = Some(ready);
        self.set_active_tools_by_name(&self.get_active_tool_names());
    }

    /// Activates `Image` or `Video` when it was waiting for a model and now has one (the user
    /// logged in). Runs before each prompt, with the plugin refresh.
    fn activate_ready_media(&self) {
        let (held, ready) = {
            let state = lock(&self.inner.state);
            (state.media_held.clone(), state.media_ready.clone())
        };
        let Some(ready) = ready else { return };
        if !held.iter().any(|name| ready(name)) {
            return;
        }
        let mut active = self.get_active_tool_names();
        active.extend(held);
        self.set_active_tools_by_name(&active);
    }

    /// Marks the session a subagent (`--task-id`, or a depth above 0). A subagent exposes no
    /// plugin MCP tool, even from a hub that has one (`docs/design/subagents.md`). Set before the
    /// hub is attached.
    pub fn set_subagent(&self, subagent: bool) {
        lock(&self.inner.state).subagent = subagent;
    }

    /// Attach the session's MCP servers. With `auto_activate`, a tool that appears is
    /// active at once; a mode that restricts the active tools passes `false`. `dispose`
    /// shuts the hub down.
    pub fn attach_mcp(&self, hub: Arc<McpHub>, auto_activate: bool) {
        *lock(&self.inner.mcp) = Some(hub);
        lock(&self.inner.state).mcp_auto_active = auto_activate;
        self.sync_mcp_tools();
    }

    /// The MCP hub attached by [`attach_mcp`](Self::attach_mcp).
    pub fn mcp(&self) -> Option<Arc<McpHub>> {
        lock(&self.inner.mcp).clone()
    }

    /// Attach the session's plugin source (PL-4) and register its tools now. Returns the problems
    /// the build found. Attach before [`attach_mcp`](Self::attach_mcp): a hub attached later is
    /// the one the source's refresh replaces.
    pub fn attach_plugins(&self, source: Arc<dyn PluginSource>) -> Vec<String> {
        let generation = source.generation();
        let servers = source.mcp_servers();
        let (tools, notices) = source.tools(&self.tool_names_taken());
        let auto_activate = source.auto_activate();
        *lock(&self.inner.plugin_source) = Some(source);
        {
            let mut state = lock(&self.inner.state);
            state.plugin_generation = Some(generation);
            state.plugin_mcp_servers = servers;
        }
        self.set_plugin_tools(tools, auto_activate);
        notices
    }

    /// Print and rpc call this with `true`: a plugin change that builds a new MCP hub waits, on
    /// a blocking thread, up to `STARTUP_WAIT` for its servers before the next prompt. The TUI
    /// passes `false` and never waits.
    pub fn set_wait_for_mcp_startup(&self, wait: bool) {
        lock(&self.inner.state).wait_for_mcp_startup = wait;
    }

    /// Brings the plugin tools and the MCP hub in line with the plugins, when they changed since
    /// the last check. Runs before each prompt, between the turns of a run and on `/reload`, so
    /// a change made by `/plugin`, by the model's plugin tools or by hand applies from the next
    /// turn. The problems of the build wait for [`take_plugin_notices`](Self::take_plugin_notices).
    pub fn refresh_plugins(&self) {
        self.refresh_plugins_swapped();
    }

    /// [`refresh_plugins`](Self::refresh_plugins), returning the new MCP hub when it built one.
    fn refresh_plugins_swapped(&self) -> Option<Arc<McpHub>> {
        self.activate_ready_media();
        let source = lock(&self.inner.plugin_source).clone()?;
        // Read the generation before building: a change made meanwhile is built next time.
        let generation = source.generation();
        {
            let mut state = lock(&self.inner.state);
            if state.plugin_generation == Some(generation) {
                return None;
            }
            state.plugin_generation = Some(generation);
        }
        let servers = source.mcp_servers();
        let (tools, notices) = source.tools(&self.tool_names_taken());
        lock(&self.inner.state).plugin_notices.extend(notices);
        self.set_plugin_tools(tools, source.auto_activate());
        // Only a change to the plugins' MCP servers builds the hub again: a running server keeps
        // its connection and its tools when just the plugin tools changed.
        let servers_changed = {
            let mut state = lock(&self.inner.state);
            let changed = servers.is_none() || state.plugin_mcp_servers != servers;
            state.plugin_mcp_servers = servers;
            changed
        };
        if !servers_changed || self.mcp().is_none() {
            return None;
        }
        let hub = source.mcp_hub()?;
        let old = lock(&self.inner.mcp).replace(hub.clone());
        // A new hub has its own tool-list generation, so the sync must not skip it.
        lock(&self.inner.state).mcp_generation = None;
        if let Some(old) = old {
            // Stops on the io runtime: the turn being prepared does not wait for it.
            old.shutdown_in_background();
        }
        self.sync_mcp_tools();
        Some(hub)
    }

    /// Waits, on a blocking thread, for the servers of a new hub to finish starting, up to
    /// `STARTUP_WAIT`, when this session waits (print and rpc). A server still connecting then
    /// is reported as a notice and its tools are picked up at a later turn.
    async fn wait_for_new_mcp_hub(&self, hub: Arc<McpHub>) {
        let slow = tokio::task::spawn_blocking(move || hub.wait_for_startup(STARTUP_WAIT))
            .await
            .unwrap_or_default();
        {
            let mut state = lock(&self.inner.state);
            for server in slow {
                state.plugin_notices.push(format!(
                    "MCP server {} did not finish starting within {} s; its tools are skipped for this run.",
                    server.name,
                    STARTUP_WAIT.as_secs()
                ));
            }
        }
        self.sync_mcp_tools();
    }

    /// The problems the last plugin build found, once: the caller shows them.
    pub fn take_plugin_notices(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.inner.state).plugin_notices)
    }

    /// Names a plugin tool must not take, with the origin that holds each: the built-in tools,
    /// the session's own tools and the MCP tools already loaded.
    fn tool_names_taken(&self) -> Vec<(String, ToolOrigin)> {
        let state = lock(&self.inner.state);
        state
            .base_tool_definitions
            .iter()
            .chain(self.inner.custom_tools.iter())
            .chain(state.client_tools.iter())
            .chain(state.mcp_tools.iter())
            .map(|t| (t.name.clone(), t.origin.clone()))
            .collect()
    }

    /// Replaces the plugin tools. A tool that is new is active at once when `auto_activate`; a
    /// tool that is gone leaves the active set.
    fn set_plugin_tools(&self, tools: Vec<ToolDefinition>, auto_activate: bool) {
        let names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
        let previous: Vec<String> = {
            let mut state = lock(&self.inner.state);
            let previous = state.plugin_tools.iter().map(|t| t.name.clone()).collect();
            state.plugin_tools = tools;
            previous
        };
        if names.is_empty() && previous.is_empty() {
            return;
        }
        let mut active: Vec<String> = self
            .get_active_tool_names()
            .into_iter()
            .filter(|n| !previous.contains(n) || names.contains(n))
            .collect();
        if auto_activate {
            for name in &names {
                if !previous.contains(name) && !active.contains(name) {
                    active.push(name.clone());
                }
            }
        }
        self.refresh_tool_registry(Some(active), false);
    }

    /// Replaces the tools an app-server client registered on this session (`dynamicTools`). Each
    /// must have a [`ToolOrigin::Client`] origin and a name that
    /// [`valid_plugin_tool_name`](hoocode_agent_types::valid_plugin_tool_name) accepts, unique
    /// (any case) among them and not taken by another tool of the session. On any problem nothing
    /// changes and the error names it. A new tool is active at once; a tool that is gone leaves
    /// the active set. Takes effect on the next turn. Like plugin tools, they follow the session's
    /// allow and deny lists.
    pub fn set_client_tools(&self, tools: Vec<ToolDefinition>) -> std::result::Result<(), String> {
        let mut seen: HashSet<String> = HashSet::new();
        for tool in &tools {
            if !matches!(tool.origin, ToolOrigin::Client { .. }) {
                return Err(format!("tool {} is not a client tool", tool.name));
            }
            if !hoocode_agent_types::valid_plugin_tool_name(&tool.name) {
                return Err(format!(
                    "tool name {:?} is not valid: use letters, digits, _ and -, start with a letter, at most 64 characters, no mcp__ prefix",
                    tool.name
                ));
            }
            if !seen.insert(tool.name.to_ascii_lowercase()) {
                return Err(format!("tool {} is listed twice", tool.name));
            }
        }
        let names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
        let previous: Vec<String> = {
            let mut state = lock(&self.inner.state);
            let taken = state
                .base_tool_definitions
                .iter()
                .chain(self.inner.custom_tools.iter())
                .chain(state.plugin_tools.iter())
                .chain(state.mcp_tools.iter())
                .find(|t| seen.contains(&t.name.to_ascii_lowercase()));
            if let Some(taken) = taken {
                return Err(format!(
                    "tool name {} is already taken by {}",
                    taken.name,
                    taken.origin.describe()
                ));
            }
            let previous = state.client_tools.iter().map(|t| t.name.clone()).collect();
            state.client_tools = tools;
            previous
        };
        if names.is_empty() && previous.is_empty() {
            return Ok(());
        }
        let mut active: Vec<String> = self
            .get_active_tool_names()
            .into_iter()
            .filter(|n| !previous.contains(n) || names.contains(n))
            .collect();
        for name in &names {
            if !active.contains(name) {
                active.push(name.clone());
            }
        }
        self.refresh_tool_registry(Some(active), false);
        Ok(())
    }

    /// Sets the standing instructions an app-server client gives this session
    /// (`developerInstructions`). They are added to the system prompt, after any appended prompt
    /// of the session's own. `None` or blank text removes them. Takes effect on the next
    /// turn.
    pub fn set_client_instructions(&self, text: Option<String>) {
        let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        {
            let mut state = lock(&self.inner.state);
            if state.client_instructions == text {
                return;
            }
            state.client_instructions = text;
        }
        self.set_active_tools_by_name(&self.get_active_tool_names());
    }

    /// The standing instructions an app-server client gave this session, if any.
    pub fn client_instructions(&self) -> Option<String> {
        lock(&self.inner.state).client_instructions.clone()
    }

    /// Takes the hub's tool list when it changed since the last sync. Runs before each prompt
    /// and between the turns of a run, so a tool list change applies from the next turn.
    fn sync_mcp_tools(&self) {
        let Some(hub) = self.mcp() else { return };
        let (generation, tools) = hub.tool_definitions();
        let tools = if lock(&self.inner.state).subagent {
            crate::mcp::without_plugin_mcp_tools(tools)
        } else {
            tools
        };
        let (tools, collisions) = {
            let state = lock(&self.inner.state);
            let mut holders: HashMap<String, ToolOrigin> = state
                .base_tool_definitions
                .iter()
                .chain(self.inner.custom_tools.iter())
                .chain(state.client_tools.iter())
                .chain(state.plugin_tools.iter())
                .map(|t| (t.name.to_ascii_lowercase(), t.origin.clone()))
                .collect();
            admit_new_tools(tools, &mut holders)
        };
        let names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
        let (previous, auto_activate) = {
            let mut state = lock(&self.inner.state);
            if state.mcp_generation == Some(generation) {
                return;
            }
            state.mcp_generation = Some(generation);
            state.plugin_notices.extend(collisions);
            let previous: Vec<String> = state.mcp_tools.iter().map(|t| t.name.clone()).collect();
            state.mcp_tools = tools;
            (previous, state.mcp_auto_active)
        };
        if names.is_empty() && previous.is_empty() {
            return;
        }
        // Keep tools that are still there (with their active state); drop removed ones.
        let mut active: Vec<String> = self
            .get_active_tool_names()
            .into_iter()
            .filter(|n| !previous.contains(n) || names.contains(n))
            .collect();
        if auto_activate {
            for name in &names {
                if !previous.contains(name) && !active.contains(name) {
                    active.push(name.clone());
                }
            }
        }
        self.refresh_tool_registry(Some(active), false);
    }

    /// `_rebuildSystemPrompt`.
    fn rebuild_system_prompt(&self, tool_names: &[String]) -> String {
        let (valid, snippets, guidelines, scoped) = {
            let state = lock(&self.inner.state);
            let valid: Vec<String> = tool_names
                .iter()
                .filter(|name| state.tool_registry.iter().any(|t| t.name == **name))
                .cloned()
                .collect();
            let mut snippets = Vec::new();
            let mut guidelines = Vec::new();
            for name in &valid {
                if let Some(snippet) = state.tool_prompt_snippets.get(name) {
                    snippets.push((name.clone(), snippet.clone()));
                }
                if let Some(g) = state.tool_prompt_guidelines.get(name) {
                    guidelines.extend(g.iter().cloned());
                }
            }
            (valid, snippets, guidelines, state.scoped_models.clone())
        };
        let has_agent_tool = valid.iter().any(|n| n == "Agent");
        // The agents are listed only while the Agent tool is active.
        let agents = if has_agent_tool {
            hoocode_code_resources::load_agent_registry(
                &hoocode_code_resources::LoadAgentRegistryOptions::new(
                    self.inner.cwd.to_string_lossy(),
                ),
            )
            .list()
            .iter()
            .map(|a| hoocode_code_prompts::PromptAgent {
                name: a.name.clone(),
                description: a.description.clone(),
                tools: a.tools.clone().unwrap_or_default(),
                work: agent_job(a.model.as_deref()),
                model: a
                    .model
                    .clone()
                    .filter(|_| agent_job(a.model.as_deref()).is_none()),
            })
            .collect()
        } else {
            Vec::new()
        };
        let loader = &self.inner.resource_loader;
        let mut append = loader.append_system_prompt();
        if let Some(section) = models_section(&scoped, has_agent_tool, &valid) {
            append.push(section);
        }
        let instructions = lock(&self.inner.state).client_instructions.clone();
        if let Some(text) = instructions {
            append.push(text);
        }
        hoocode_code_prompts::build_system_prompt(&BuildSystemPromptOptions {
            custom_prompt: loader.system_prompt(),
            append_system_prompt: (!append.is_empty()).then(|| append.join("\n\n")),
            selected_tools: Some(valid),
            tool_snippets: snippets,
            prompt_guidelines: guidelines,
            cwd: self.inner.cwd.to_string_lossy().into_owned(),
            context_files: loader.context_files(),
            skills: loader.skills(),
            agents,
            ..Default::default()
        })
    }

    // ------------------------------------------------------------------
    // Prompting
    // ------------------------------------------------------------------

    fn split_command(text: &str) -> (&str, &str) {
        let body = &text[1..];
        match body.find(' ') {
            Some(i) => (&body[..i], &body[i + 1..]),
            None => (body, ""),
        }
    }

    pub(crate) fn has_configured_auth(&self, model: &Model) -> bool {
        self.inner
            .model_registry
            .has_configured_auth(model, self.inner.auth.as_ref())
    }

    /// `prompt()`: run extension commands, expand skills and templates, queue
    /// while streaming (per `streaming_behavior`), else validate the model and
    /// its auth and run a turn.
    pub async fn prompt(&self, text: &str, mut options: PromptOptions) -> Result<()> {
        let preflight = Preflight {
            callback: options.preflight_result.take(),
            reported: Default::default(),
        };
        let result = self.prompt_inner(text, options, &preflight).await;
        // Anything that failed before the turn started is a preflight failure.
        if result.is_err() {
            preflight.report(false);
        }
        result
    }

    async fn prompt_inner(
        &self,
        text: &str,
        options: PromptOptions,
        preflight: &Preflight,
    ) -> Result<()> {
        let fresh_hub = self.refresh_plugins_swapped();
        self.sync_mcp_tools();
        if let Some(hub) = fresh_hub {
            if lock(&self.inner.state).wait_for_mcp_startup {
                self.wait_for_new_mcp_hub(hub).await;
            }
        }
        if options.expand_prompt_templates && text.starts_with('/') {
            let (name, args) = Self::split_command(text);
            if self.inner.extensions.has_command(name) {
                if let Err(error) = self.inner.extensions.run_command(name, args).await {
                    self.inner.extensions.emit_error(ExtensionError {
                        extension_path: format!("command:{name}"),
                        event: "command".into(),
                        error,
                    });
                }
                preflight.report(true);
                return Ok(());
            }
        }

        let images = options.images;
        let expanded = if options.expand_prompt_templates {
            self.inner.resource_loader.expand_input(text)
        } else {
            crate::hooks::ExpandedInput::plain(text)
        };

        // `agent_end` reaches listeners (including RPC clients, which may prompt
        // at once) before the run releases its slot. A plain prompt in that
        // window waits for the release, bounded, rather than being refused.
        if options.streaming_behavior.is_none() && self.inner.run_ended.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                self.inner.agent.wait_for_idle(),
            )
            .await;
        }
        if self.is_streaming() {
            match options.streaming_behavior {
                None => {
                    return err(
                        "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.",
                    )
                }
                Some(StreamingBehavior::FollowUp) => self.queue_follow_up(&expanded.text, &images),
                Some(StreamingBehavior::Steer) => self.queue_steer(&expanded.text, &images),
            }
            preflight.report(true);
            return Ok(());
        }

        self.flush_pending_bash_messages();

        let Some(model) = self.model() else {
            return err(format_no_model_selected_message());
        };
        if !self.has_configured_auth(&model) {
            if self.inner.auth.is_oauth(&model.provider) {
                return err(format_auth_failed_message(&model.provider));
            }
            return err(format_no_api_key_found_message(&model.provider));
        }
        // Compact first if the last response (aborted ones included) calls for it.
        let last_assistant = self.inner.agent.with_state(|s| {
            s.messages.iter().rev().find_map(|m| match m {
                AgentMessage::Assistant(a) => Some(a.clone()),
                _ => None,
            })
        });
        if let Some(last_assistant) = last_assistant {
            self.check_compaction(&last_assistant, false).await;
        }

        let mut messages = Vec::new();
        let user_message_text = match expanded.template {
            Some(kind) if kind != TemplateKind::User && !expanded.args.trim().is_empty() => {
                expanded.args.clone()
            }
            _ => expanded.text.clone(),
        };
        if expanded.template == Some(TemplateKind::Context) {
            messages.push(AgentMessage::Custom(CustomMessage {
                custom_type: "slash_command".into(),
                content: UserContent::Text(expanded.text.clone()),
                display: false,
                details: None,
                timestamp: hoocode_ai_types::now_ms(),
            }));
        }
        messages.push(user_message(&user_message_text, &images));
        let base_prompt = {
            let mut state = lock(&self.inner.state);
            messages.extend(
                state
                    .pending_next_turn_messages
                    .drain(..)
                    .map(AgentMessage::Custom),
            );
            state.base_system_prompt.clone()
        };
        // `before_agent_start` handlers may replace the prompt; else reset to base.
        let mut system_prompt = self
            .inner
            .extensions
            .before_agent_start(&expanded.text, &base_prompt)
            .filter(|p| !p.is_empty())
            .unwrap_or(base_prompt);
        if expanded.template == Some(TemplateKind::System) {
            if !system_prompt.is_empty() {
                system_prompt.push_str("\n\n");
            }
            system_prompt.push_str(&expanded.text);
        }
        self.inner.agent.set_system_prompt(system_prompt);

        preflight.report(true);
        self.inner
            .agent
            .prompt(messages)
            .await
            .map_err(|e| AgentSessionError(e.0))?;
        self.wait_for_retry().await;
        Ok(())
    }

    fn throw_if_extension_command(&self, text: &str) -> Result<()> {
        if !text.starts_with('/') {
            return Ok(());
        }
        let (name, _) = Self::split_command(text);
        if self.inner.extensions.has_command(name) {
            return err(format!(
                "Extension command \"/{name}\" cannot be queued. Use prompt() or execute the command when not streaming."
            ));
        }
        Ok(())
    }

    /// Queue a steering message: delivered after the current tool calls,
    /// before the next LLM call. Extension commands cannot be queued.
    pub fn steer(&self, text: &str, images: &[ImageContent]) -> Result<()> {
        self.throw_if_extension_command(text)?;
        let expanded = self.inner.resource_loader.expand_input(text);
        self.queue_steer(&expanded.text, images);
        Ok(())
    }

    /// Queue a follow-up: delivered once the agent would otherwise stop.
    pub fn follow_up(&self, text: &str, images: &[ImageContent]) -> Result<()> {
        self.throw_if_extension_command(text)?;
        let expanded = self.inner.resource_loader.expand_input(text);
        self.queue_follow_up(&expanded.text, images);
        Ok(())
    }

    fn queue_steer(&self, text: &str, images: &[ImageContent]) {
        lock(&self.inner.state)
            .steering_messages
            .push(text.to_string());
        self.emit_queue_update();
        self.inner.agent.steer(user_message(text, images));
    }

    fn queue_follow_up(&self, text: &str, images: &[ImageContent]) {
        lock(&self.inner.state)
            .follow_up_messages
            .push(text.to_string());
        self.emit_queue_update();
        self.inner.agent.follow_up(user_message(text, images));
    }

    /// `sendCustomMessage`: queue while streaming (steer unless `FollowUp`),
    /// hold for the next prompt (`NextTurn`), start a turn (`trigger_turn`), or
    /// append it to the transcript and session.
    pub async fn send_custom_message(
        &self,
        custom_type: &str,
        content: UserContent,
        display: bool,
        details: Option<serde_json::Value>,
        trigger_turn: bool,
        deliver_as: Option<DeliverAs>,
    ) -> Result<()> {
        let message = CustomMessage {
            custom_type: custom_type.to_string(),
            content,
            display,
            details,
            timestamp: hoocode_ai_types::now_ms(),
        };
        if deliver_as == Some(DeliverAs::NextTurn) {
            lock(&self.inner.state)
                .pending_next_turn_messages
                .push(message);
        } else if self.is_streaming() {
            if deliver_as == Some(DeliverAs::FollowUp) {
                self.inner.agent.follow_up(AgentMessage::Custom(message));
            } else {
                self.inner.agent.steer(AgentMessage::Custom(message));
            }
        } else if trigger_turn {
            self.inner
                .agent
                .prompt(AgentMessage::Custom(message))
                .await
                .map_err(|e| AgentSessionError(e.0))?;
        } else {
            let agent_message = AgentMessage::Custom(message.clone());
            self.inner.agent.append_message(agent_message.clone());
            lock(&self.inner.session_manager).append_custom_message(
                message.custom_type,
                message.content,
                message.display,
                message.details,
            );
            self.emit(AgentSessionEvent::Agent(AgentEvent::MessageStart {
                message: agent_message.clone(),
            }));
            self.emit(AgentSessionEvent::Agent(AgentEvent::MessageEnd {
                message: agent_message,
            }));
        }
        Ok(())
    }

    /// `sendUserMessage`: always a turn; `deliver_as` queues it while streaming.
    /// Text parts are joined with newlines; images ride along.
    pub async fn send_user_message(
        &self,
        content: UserContent,
        deliver_as: Option<StreamingBehavior>,
    ) -> Result<()> {
        let (text, images) = match content {
            UserContent::Text(text) => (text, Vec::new()),
            UserContent::Blocks(blocks) => {
                let mut texts = Vec::new();
                let mut images = Vec::new();
                for block in blocks {
                    match block {
                        Content::Text(t) => texts.push(t.text),
                        Content::Image(i) => images.push(i),
                        _ => {}
                    }
                }
                (texts.join("\n"), images)
            }
        };
        self.prompt(
            &text,
            PromptOptions {
                expand_prompt_templates: false,
                images,
                streaming_behavior: deliver_as,
                source: InputSource::Extension,
                preflight_result: None,
            },
        )
        .await
    }

    /// `clearQueue()`: drop and return the queued texts.
    pub fn clear_queue(&self) -> (Vec<String>, Vec<String>) {
        let cleared = {
            let mut state = lock(&self.inner.state);
            (
                std::mem::take(&mut state.steering_messages),
                std::mem::take(&mut state.follow_up_messages),
            )
        };
        self.inner.agent.clear_all_queues();
        self.emit_queue_update();
        cleared
    }

    /// Takes back the newest queued message: the last follow-up, else the last
    /// steering message. The rest of the queue is untouched. `None` when nothing
    /// is queued.
    pub fn take_last_queued(&self) -> Option<String> {
        let mut state = lock(&self.inner.state);
        let from_follow_up = !state.follow_up_messages.is_empty();
        if !from_follow_up && state.steering_messages.is_empty() {
            return None;
        }
        // The agent's queue decides. It is popped first, under the state lock,
        // and the text comes back only if it gave up a message. A message it has
        // already taken into a turn is not also returned to the editor.
        let agent_gave_up = if from_follow_up {
            self.inner.agent.pop_last_follow_up().is_some()
        } else {
            self.inner.agent.pop_last_steer().is_some()
        };
        let text = if from_follow_up {
            state.follow_up_messages.pop()
        } else {
            state.steering_messages.pop()
        };
        drop(state);
        self.emit_queue_update();
        if agent_gave_up {
            text
        } else {
            None
        }
    }

    /// Steering plus follow-up messages still queued.
    pub fn pending_message_count(&self) -> usize {
        let state = lock(&self.inner.state);
        state.steering_messages.len() + state.follow_up_messages.len()
    }

    pub fn get_steering_messages(&self) -> Vec<String> {
        lock(&self.inner.state).steering_messages.clone()
    }

    pub fn get_follow_up_messages(&self) -> Vec<String> {
        lock(&self.inner.state).follow_up_messages.clone()
    }

    /// Abort the current run and wait until the agent is idle.
    pub async fn abort(&self) {
        self.abort_retry();
        self.inner.agent.abort();
        self.inner.agent.wait_for_idle().await;
    }

    /// [`Self::abort`] because the session is ending (quit, shutdown): the
    /// results for tool calls the abort cuts short say the session ended.
    pub async fn abort_for_shutdown(&self) {
        self.abort_retry();
        self.inner.agent.abort_for_shutdown();
        self.inner.agent.wait_for_idle().await;
    }

    /// Persist an error result for each tool call of the last assistant
    /// message that has none yet, so the log shows the session ended there.
    /// For shutdown, after the abort had its chance to settle the calls; a
    /// late real result for an answered call is not persisted. Returns how
    /// many calls it answered.
    pub fn close_unanswered_tool_calls(&self) -> usize {
        self.close_unanswered_tool_calls_with(SESSION_ENDED_RESULT)
    }

    /// [`Self::close_unanswered_tool_calls`] with the result text `text`.
    pub(crate) fn close_unanswered_tool_calls_with(&self, text: &str) -> usize {
        // The session manager first, as the persisting event handler takes them.
        let mut manager = lock(&self.inner.session_manager);
        let mut calls = lock(&self.inner.unanswered_calls);
        answer_unanswered(&mut calls, &mut manager, text)
    }

    /// [`Self::close_unanswered_tool_calls`] for an exit path that must not
    /// block (a signal, a stuck UI): does nothing when a lock is busy.
    pub fn try_close_unanswered_tool_calls(&self) -> Option<usize> {
        let mut manager = self.inner.session_manager.try_lock().ok()?;
        let mut calls = self.inner.unanswered_calls.try_lock().ok()?;
        Some(answer_unanswered(
            &mut calls,
            &mut manager,
            SESSION_ENDED_RESULT,
        ))
    }

    // ------------------------------------------------------------------
    // Model and thinking level
    // ------------------------------------------------------------------

    /// Switch this session's model. Saved to the session file only: the
    /// default model in settings is never changed by a switch, so one
    /// session (a TUI, a Discord thread, an RPC client) can't move another's.
    pub(crate) fn apply_model(&self, model: &Model) {
        self.inner.agent.set_model(model.clone());
        lock(&self.inner.session_manager).append_model_change(&model.provider, &model.id);
    }

    /// `setModel`: requires configured auth; saved to the session only.
    pub fn set_model(&self, model: Model) -> Result<()> {
        // Every caller (the pickers, rpc, app-server) passes here.
        if model.is_media_only() {
            return err(format!(
                "{}/{} only makes images or videos; it cannot be the chat model",
                model.provider, model.id
            ));
        }
        if !self.has_configured_auth(&model) {
            return err(format!("No API key for {}/{}", model.provider, model.id));
        }
        let thinking_level = self.thinking_level_for_model_switch(None);
        self.apply_model(&model);
        self.set_thinking_level(thinking_level);
        // The user picked a model: never switch away from it on their behalf.
        self.clear_model_fallbacks();
        Ok(())
    }

    /// `cycleModel`: through `--models` when set, else every available model.
    /// `None` when there is nothing to switch to.
    pub fn cycle_model(&self, direction: CycleDirection) -> Option<ModelCycleResult> {
        let result = if lock(&self.inner.state).scoped_models.is_empty() {
            self.cycle_available_model(direction)
        } else {
            self.cycle_scoped_model(direction)
        };
        // The user picked a model: never switch away from it, and never save
        // a model an earlier fallback switched to.
        if result.is_some() {
            self.clear_model_fallbacks();
        }
        result
    }

    fn next_index(current: Option<usize>, len: usize, direction: CycleDirection) -> usize {
        let current = current.unwrap_or(0);
        match direction {
            CycleDirection::Forward => (current + 1) % len,
            CycleDirection::Backward => (current + len - 1) % len,
        }
    }

    fn cycle_scoped_model(&self, direction: CycleDirection) -> Option<ModelCycleResult> {
        // One step for each model: one that does two kinds of work is listed twice.
        let mut scoped: Vec<ResolvedScoped> = Vec::new();
        for entry in self.resolved_scoped_models() {
            let known = scoped
                .iter()
                .any(|s| hoocode_ai_models::models_are_equal(Some(&s.model), Some(&entry.model)));
            if !known && self.has_configured_auth(&entry.model) {
                scoped.push(entry);
            }
        }
        if scoped.len() <= 1 {
            return None;
        }
        let current = self.model();
        let index = scoped
            .iter()
            .position(|s| hoocode_ai_models::models_are_equal(Some(&s.model), current.as_ref()));
        let next = &scoped[Self::next_index(index, scoped.len(), direction)];
        // A saved effort is applied, clamped to the model (decision 5). With
        // none, the current level is kept.
        let saved_effort = next
            .effort
            .clone()
            .map(|level| clamp_effort(level, &next.model));
        let thinking_level = self.thinking_level_for_model_switch(saved_effort);
        self.apply_model(&next.model);
        self.set_thinking_level(thinking_level);
        Some(ModelCycleResult {
            model: next.model.clone(),
            thinking_level: self.thinking_level(),
            is_scoped: true,
        })
    }

    fn cycle_available_model(&self, direction: CycleDirection) -> Option<ModelCycleResult> {
        let available: Vec<Model> = self
            .inner
            .model_registry
            .get_available(self.inner.auth.as_ref())
            .into_iter()
            .cloned()
            .collect();
        if available.len() <= 1 {
            return None;
        }
        let current = self.model();
        let index = available
            .iter()
            .position(|m| hoocode_ai_models::models_are_equal(Some(m), current.as_ref()));
        let next = available[Self::next_index(index, available.len(), direction)].clone();
        let thinking_level = self.thinking_level_for_model_switch(None);
        self.apply_model(&next);
        self.set_thinking_level(thinking_level);
        Some(ModelCycleResult {
            model: next,
            thinking_level: self.thinking_level(),
            is_scoped: false,
        })
    }

    /// `setThinkingLevel`: clamped to the model; saved to the session on change.
    pub fn set_thinking_level(&self, level: ThinkingLevel) {
        let available = self.get_available_thinking_levels();
        let effective = if available.contains(&level) {
            level
        } else {
            match self.model() {
                Some(model) => hoocode_ai_models::clamp_thinking_level(&model, &level),
                None => ThinkingLevel::Off,
            }
        };
        let previous = self.thinking_level();
        self.inner.agent.set_thinking_level(effective.clone());
        if effective != previous {
            // Session only, like the model: settings keep the default.
            lock(&self.inner.session_manager)
                .append_thinking_level_change(thinking_level_str(&effective));
            self.emit(AgentSessionEvent::ThinkingLevelChanged { level: effective });
        }
    }

    /// `cycleThinkingLevel`: one step, wrapping; `None` without thinking support.
    pub fn cycle_thinking_level(&self, direction: CycleDirection) -> Option<ThinkingLevel> {
        if !self.supports_thinking() {
            return None;
        }
        let levels = self.get_available_thinking_levels();
        let current = levels.iter().position(|l| *l == self.thinking_level());
        let len = levels.len();
        // indexOf -1 steps to 0 (forward) or len-2 (backward), as in TS.
        let current = current.map_or(-1, |i| i as isize);
        let step = match direction {
            CycleDirection::Forward => 1,
            CycleDirection::Backward => -1,
        };
        let next = levels[((current + step + len as isize) as usize) % len].clone();
        self.set_thinking_level(next.clone());
        Some(next)
    }

    /// Thinking levels the current model supports.
    pub fn get_available_thinking_levels(&self) -> Vec<ThinkingLevel> {
        match self.model() {
            Some(model) => hoocode_ai_models::get_supported_thinking_levels(&model),
            None => THINKING_LEVELS.to_vec(),
        }
    }

    pub fn supports_thinking(&self) -> bool {
        self.model().is_some_and(|m| m.reasoning)
    }

    pub(crate) fn thinking_level_for_model_switch(
        &self,
        explicit: Option<ThinkingLevel>,
    ) -> ThinkingLevel {
        if let Some(level) = explicit {
            return level;
        }
        if !self.supports_thinking() {
            return lock(&self.inner.settings)
                .default_thinking_level()
                .map(ThinkingLevel::from)
                .unwrap_or(DEFAULT_THINKING_LEVEL);
        }
        self.thinking_level()
    }

    /// Set the steering mode; saved to settings.
    pub fn set_steering_mode(&self, mode: QueueMode) {
        self.inner
            .agent
            .set_steering_mode(to_agent_queue_mode(mode));
        lock(&self.inner.settings).set_steering_mode(mode);
    }

    /// Set the follow-up mode; saved to settings.
    pub fn set_follow_up_mode(&self, mode: QueueMode) {
        self.inner
            .agent
            .set_follow_up_mode(to_agent_queue_mode(mode));
        lock(&self.inner.settings).set_follow_up_mode(mode);
    }

    // ------------------------------------------------------------------
    // Bash
    // ------------------------------------------------------------------

    /// `executeBash`: run a user command (the `!` prefix) with the configured
    /// prefix and shell, and record it. Blocks until the command ends; call
    /// [`AgentSession::abort_bash`] from elsewhere to cancel it.
    pub fn execute_bash(
        &self,
        command: &str,
        on_chunk: Option<&mut dyn FnMut(&str)>,
        exclude_from_context: bool,
        operations: Option<&dyn BashOperations>,
    ) -> Result<BashResult> {
        let signal = AbortSignal::new();
        lock(&self.inner.state).bash_abort = Some(signal.clone());
        let (prefix, shell_path, bash_nice) = {
            let settings = lock(&self.inner.settings);
            (
                settings.shell_command_prefix(),
                settings.shell_path(),
                settings.performance_bash_nice(),
            )
        };
        let resolved = match prefix {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}\n{command}"),
            _ => command.to_string(),
        };
        let cwd = PathBuf::from(self.session_manager().cwd());
        let local = LocalBashOperations::new(shell_path).with_nice(bash_nice);
        let result = execute_bash_with_operations(
            &resolved,
            &cwd,
            operations.unwrap_or(&local),
            BashExecutorOptions {
                on_chunk,
                signal: Some(signal),
            },
        );
        lock(&self.inner.state).bash_abort = None;
        let result = result.map_err(|e| AgentSessionError(e.to_string()))?;
        self.record_bash_result(command, &result, exclude_from_context);
        Ok(result)
    }

    /// `recordBashResult`: add a bash run to the transcript and session; while
    /// streaming it waits for the next prompt so tool call/result pairs stay intact.
    pub fn record_bash_result(
        &self,
        command: &str,
        result: &BashResult,
        exclude_from_context: bool,
    ) {
        let message = BashExecutionMessage {
            command: command.to_string(),
            output: result.output.clone(),
            exit_code: result.exit_code.map(i64::from),
            cancelled: result.cancelled,
            truncated: result.truncated,
            full_output_path: result.full_output_path.clone(),
            timestamp: hoocode_ai_types::now_ms(),
            exclude_from_context: exclude_from_context.then_some(true),
        };
        if self.is_streaming() {
            lock(&self.inner.state).pending_bash_messages.push(message);
        } else {
            let message = AgentMessage::BashExecution(message);
            self.inner.agent.append_message(message.clone());
            lock(&self.inner.session_manager).append_message(message);
        }
    }

    /// Cancel the running bash command.
    pub fn abort_bash(&self) {
        if let Some(signal) = &lock(&self.inner.state).bash_abort {
            signal.abort();
        }
    }

    pub fn is_bash_running(&self) -> bool {
        lock(&self.inner.state).bash_abort.is_some()
    }

    pub fn has_pending_bash_messages(&self) -> bool {
        !lock(&self.inner.state).pending_bash_messages.is_empty()
    }

    fn flush_pending_bash_messages(&self) {
        let pending = std::mem::take(&mut lock(&self.inner.state).pending_bash_messages);
        for message in pending {
            let message = AgentMessage::BashExecution(message);
            self.inner.agent.append_message(message.clone());
            lock(&self.inner.session_manager).append_message(message);
        }
    }

    // ------------------------------------------------------------------
    // Session info, stats, export
    // ------------------------------------------------------------------

    /// Set the session's display name.
    pub fn set_session_name(&self, name: &str) {
        let name = {
            let mut manager = self.session_manager();
            manager.append_session_info(Some(name), None);
            manager.session_name()
        };
        self.emit(AgentSessionEvent::SessionInfoChanged { name });
    }

    /// Set the colour slot (1-6) of the session's chip.
    pub fn set_session_color(&self, slot: u8) {
        let name = {
            let mut manager = self.session_manager();
            manager.append_session_info(None, Some(slot));
            manager.session_name()
        };
        self.emit(AgentSessionEvent::SessionInfoChanged { name });
    }

    /// User messages for the fork selector.
    pub fn get_user_messages_for_forking(&self) -> Vec<ForkableMessage> {
        stats::collect_user_messages_for_forking(&self.session_manager())
    }

    pub fn get_session_stats(&self) -> SessionStats {
        stats::compute_session_stats(
            &self.messages(),
            self.session_file()
                .map(|p| p.to_string_lossy().into_owned()),
            self.session_id(),
            self.get_context_usage(),
        )
    }

    /// How many messages the person typed (see [`stats::typed_messages`]).
    pub fn typed_messages(&self) -> usize {
        stats::typed_messages(&self.messages())
    }

    pub fn get_context_usage(&self) -> Option<ContextUsage> {
        let model = self.model();
        // Read in place: this runs every frame, and a copy of the whole
        // conversation grows with it. No `with_state` closure takes another
        // lock, so holding the session manager across it cannot deadlock.
        stats::compute_context_usage_with(model.as_ref(), &self.session_manager(), || {
            self.inner.agent.with_state(|s| {
                hoocode_agent_compaction::estimate_context_tokens(&s.messages).tokens
            })
        })
    }

    /// Export the current branch as JSONL; returns the written path.
    pub fn export_to_jsonl(&self, output_path: Option<&Path>) -> std::io::Result<PathBuf> {
        stats::export_session_branch_to_jsonl(&self.session_manager(), output_path)
    }

    /// Text of the last assistant message (`/copy`).
    pub fn get_last_assistant_text(&self) -> Option<String> {
        stats::get_last_assistant_text(&self.messages())
    }

    /// The last text, walking back past a tool-only final message, and whether
    /// it is stale (tool calls followed it) (subagent summaries).
    pub fn last_assistant_text_with_origin(&self) -> Option<(String, bool)> {
        stats::last_assistant_text_with_origin(&self.messages())
    }

    /// The conversation as markdown (`/copy`).
    pub fn get_transcript_markdown(&self, selection: &TranscriptSelection) -> String {
        stats::session_to_markdown(&self.messages(), selection)
    }

    /// Tools as the agent runs them (for callers that need `AgentTools`).
    pub fn agent_tools(&self) -> AgentTools {
        self.inner.agent.with_state(|s| s.tools.clone())
    }
}

/// The names the built-in `Image` and `Video` tools have (`hoocode_code_tool_image`).
const IMAGE_TOOL: &str = "Image";
const VIDEO_TOOL: &str = "Video";

/// Whether `name` with `origin` is the built-in tool `tool`. A plugin or MCP tool of the same
/// name is not, and is not held back by its setting.
fn is_builtin(tool: &str, name: &str, origin: &ToolOrigin) -> bool {
    name == tool && *origin == ToolOrigin::BuiltIn
}

/// Whether a tool list (`--tools` / `--disallowed-tools`) takes a tool. An entry is a
/// selector (`plugin:<p>`, `mcp:<s>`, ... see `ToolSelector`): a name matches the tool of that
/// model-facing name, and a qualified form matches by origin. A malformed entry matches nothing.
pub(crate) fn tool_listed(list: &HashSet<String>, name: &str, origin: &ToolOrigin) -> bool {
    list.iter().any(|entry| {
        ToolSelector::parse(entry).is_ok_and(|selector| selector.matches(name, origin))
    })
}

/// Keeps the tools whose model-facing name is not in `holders` yet, and adds them to it. `holders`
/// is keyed by lowercase name (a selector matches names case-insensitively, so `Read` and `read`
/// are one name). The others are left out, and the second value says why, grouped per requesting
/// plugin or server (`collision_notices`), with the names as the tools declare them: a name is
/// never replaced silently. A tool that is kept is the first of its name in `tools`.
pub(crate) fn admit_new_tools(
    tools: Vec<ToolDefinition>,
    holders: &mut HashMap<String, ToolOrigin>,
) -> (Vec<ToolDefinition>, Vec<String>) {
    let mut kept = Vec::new();
    let mut collisions = Vec::new();
    for tool in tools {
        let key = tool.name.to_ascii_lowercase();
        match holders.get(&key) {
            Some(existing) => collisions.push(Collision {
                name: tool.name.clone(),
                origin: tool.origin.clone(),
                existing: existing.clone(),
            }),
            None => {
                holders.insert(key, tool.origin.clone());
                kept.push(tool);
            }
        }
    }
    (kept, collision_notices(&collisions))
}

#[cfg(test)]
mod collision_case_tests {
    use super::*;
    use hoocode_code_tool_api::ToolError;

    fn tool(name: &str, origin: ToolOrigin) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            origin,
            render: None,
            label: name.into(),
            description: format!("{name} tool"),
            prompt_snippet: None,
            prompt_guidelines: vec![],
            parameters: serde_json::json!({"type": "object", "properties": {}}),
            prepare_arguments: None,
            execution_mode: None,
            background: false,
            background_when: None,
            background_placeholder: None,
            ordered_start: false,
            abort_grace: None,
            preflight: None,
            execute: Arc::new(|_id, _params, _signal, _update, _ctx| {
                Err::<hoocode_agent_types::AgentToolResult, ToolError>("not run".into())
            }),
        }
    }

    #[test]
    fn names_that_differ_only_in_case_collide() {
        // A built-in `Read` holds `read`: a plugin tool of that name is not kept.
        let mut holders = HashMap::from([("read".to_owned(), ToolOrigin::BuiltIn)]);
        let plugin = ToolOrigin::Plugin {
            plugin: "foo".into(),
            tool: "read".into(),
        };
        let (kept, notices) = admit_new_tools(vec![tool("read", plugin)], &mut holders);
        assert!(kept.is_empty());
        assert_eq!(
            notices,
            ["plugin foo: 1 tool not loaded (read): name is already taken by built-in tool"]
        );
    }

    #[test]
    fn plugin_tools_named_foo_and_upper_foo_give_one_notice() {
        let mut holders = HashMap::new();
        let origin = |tool: &str| ToolOrigin::Plugin {
            plugin: "p".into(),
            tool: tool.into(),
        };
        let (kept, notices) = admit_new_tools(
            vec![tool("Foo", origin("Foo")), tool("foo", origin("foo"))],
            &mut holders,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name, "Foo", "the first one is kept");
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(
            notices[0],
            "plugin p: 1 tool not loaded (foo): name is already taken by plugin p"
        );
    }
}

#[cfg(test)]
mod unanswered_tests {
    use super::*;
    use hoocode_ai_types::{StopReason, ToolCallContent, ToolResultMessage};

    fn calling(stop_reason: StopReason, ids: &[&str]) -> AgentMessage {
        AgentMessage::Assistant(AssistantMessage {
            content: ids
                .iter()
                .map(|id| {
                    Content::ToolCall(ToolCallContent {
                        id: (*id).into(),
                        name: "Shell".into(),
                        arguments: serde_json::json!({}),
                        thought_signature: None,
                    })
                })
                .collect(),
            stop_reason,
            ..Default::default()
        })
    }

    fn result(id: &str) -> AgentMessage {
        AgentMessage::ToolResult(ToolResultMessage {
            duration_ms: None,
            tool_call_id: id.into(),
            tool_name: "Shell".into(),
            content: vec![Content::text("ok")],
            details: None,
            is_error: false,
            timestamp: 0,
        })
    }

    fn open_ids(calls: &UnansweredCalls) -> Vec<&str> {
        calls.open.iter().map(|(id, _)| id.as_str()).collect()
    }

    #[test]
    fn results_close_their_calls() {
        let mut calls = UnansweredCalls::default();
        assert!(note_persisted(
            &mut calls,
            &calling(StopReason::ToolUse, &["a", "b"])
        ));
        assert!(note_persisted(&mut calls, &result("a")));
        assert_eq!(open_ids(&calls), ["b"]);
    }

    #[test]
    fn a_user_message_after_unanswered_calls_leaves_nothing_to_answer() {
        let mut calls = UnansweredCalls::default();
        note_persisted(&mut calls, &calling(StopReason::ToolUse, &["a", "b"]));
        assert!(note_persisted(&mut calls, &AgentMessage::user_text("next")));
        assert!(
            open_ids(&calls).is_empty(),
            "a result now would be an orphan"
        );
    }

    #[test]
    fn an_aborted_response_after_unanswered_calls_leaves_nothing_to_answer() {
        let mut calls = UnansweredCalls::default();
        note_persisted(&mut calls, &calling(StopReason::ToolUse, &["a"]));
        note_persisted(&mut calls, &calling(StopReason::Aborted, &["z"]));
        assert!(open_ids(&calls).is_empty());
    }

    #[test]
    fn a_late_result_for_a_call_answered_at_shutdown_is_not_persisted() {
        let mut calls = UnansweredCalls::default();
        note_persisted(&mut calls, &calling(StopReason::ToolUse, &["a"]));
        calls.closed.insert("a".into());
        calls.open.clear();
        assert!(!note_persisted(&mut calls, &result("a")));
    }
}

#[cfg(test)]
mod tool_listed_tests {
    use super::tool_listed;
    use hoocode_agent_types::ToolOrigin;
    use std::collections::HashSet;

    fn list(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn plugin(plugin: &str, tool: &str) -> ToolOrigin {
        ToolOrigin::Plugin {
            plugin: plugin.into(),
            tool: tool.into(),
        }
    }

    fn mcp(server: &str, tool: &str) -> ToolOrigin {
        ToolOrigin::Mcp {
            server: server.into(),
            tool: tool.into(),
            plugin: None,
        }
    }

    #[test]
    fn plugin_selector_covers_that_plugins_tools_only() {
        let allowed = list(&["Read", "plugin:web"]);
        assert!(tool_listed(
            &allowed,
            "WebFetch",
            &plugin("web", "WebFetch")
        ));
        assert!(tool_listed(&allowed, "Read", &ToolOrigin::BuiltIn));
        assert!(!tool_listed(
            &allowed,
            "WebFetch",
            &plugin("docs", "WebFetch")
        ));
        assert!(!tool_listed(&allowed, "Shell", &ToolOrigin::BuiltIn));
    }

    #[test]
    fn name_selector_matches_the_model_name_on_any_origin() {
        let allowed = list(&["WebFetch"]);
        assert!(tool_listed(
            &allowed,
            "WebFetch",
            &plugin("web", "WebFetch")
        ));
        assert!(!tool_listed(
            &allowed,
            "WebSearch",
            &plugin("web", "WebSearch")
        ));
    }

    #[test]
    fn old_names_and_globs_match_nothing() {
        // No aliases and no globbing: the removed `ext_*` and `mcp_*` forms take no tool.
        let allowed = list(&["ext_*", "mcp_x_echo", "*", "ext_a*"]);
        assert!(!tool_listed(&allowed, "a", &plugin("a", "a")));
        assert!(!tool_listed(&allowed, "mcp__x__echo", &mcp("x", "echo")));
        assert!(!tool_listed(&allowed, "Shell", &ToolOrigin::BuiltIn));
    }

    #[test]
    fn mcp_selector_matches_by_server() {
        let denied = list(&["mcp:github"]);
        assert!(tool_listed(
            &denied,
            "mcp__github__create_issue",
            &mcp("github", "create_issue")
        ));
        assert!(!tool_listed(&denied, "mcp__gitlab__x", &mcp("gitlab", "x")));
        assert!(!tool_listed(&denied, "Read", &ToolOrigin::BuiltIn));
    }

    #[test]
    fn a_plugin_wildcard_in_the_disallowed_list_denies_plugin_tools() {
        let denied = list(&["plugin:*"]);
        assert!(tool_listed(&denied, "WebFetch", &plugin("web", "WebFetch")));
        assert!(!tool_listed(&denied, "Read", &ToolOrigin::BuiltIn));
    }
}

/// Whether two paths name the same file (by text, or by canonical path).
fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (a.canonicalize(), b.canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
}
