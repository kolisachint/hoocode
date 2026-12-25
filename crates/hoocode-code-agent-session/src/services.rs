//! `core/agent-session-services.ts` and the session-building core of `sdk.ts`
//! (`createAgentSession`): the agent's hooks (auth per request, context GC,
//! blocked images), model and thinking-level restore, and the built-in tools.
//!
//! Not yet: the default resource loader (10.5), auth storage and
//! `findInitialModel` (10.4b), extension flags and provider registration (12.3).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use hoocode_agent_core::{Agent, AgentOptions, ConvertToLlmFn, SharedStreamFn, TransformContextFn};
use hoocode_agent_types::{AgentMessage, AgentState, AgentTools, PermissionGate};
use hoocode_ai_types::{Content, Message, Model, StopReason, ThinkingDisplay, ThinkingLevel};
use hoocode_code_models::{
    default_model_fallbacks, find_initial_model, AuthLookup, InitialModelOptions, ModelRegistry,
    RegistryWithAuth, ResolvedScoped,
};
use hoocode_code_session::{FileEntry, SessionManager};
use hoocode_code_settings::SettingsManager;
use hoocode_code_tool_api::ToolDefinition;
use hoocode_code_tool_bash::{completion_notice, BashToolOptions, JobInfo, JobRegistry, JobState};
use hoocode_code_tools_fs::ReadToolOptions;

use crate::auth_guidance::{format_auth_failed_message, format_no_models_available_message};
use crate::hooks::{ExtensionHooks, ResourceLoader, SessionStartEvent};
use crate::session::{
    AgentSession, AgentSessionConfig, BaseTools, BaseToolsContext, DEFAULT_ACTIVE_TOOL_NAMES,
    DEFAULT_THINKING_LEVEL,
};

/// `AgentSessionRuntimeDiagnostic`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSessionRuntimeDiagnostic {
    pub kind: DiagnosticKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticKind {
    Info,
    Warning,
    Error,
}

/// `AgentSessionServices`: what every session in a process shares.
#[derive(Clone)]
pub struct AgentSessionServices {
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub auth: Arc<dyn AuthLookup + Send + Sync>,
    pub settings: Arc<Mutex<SettingsManager>>,
    pub model_registry: Arc<ModelRegistry>,
    pub resource_loader: Arc<dyn ResourceLoader>,
    pub diagnostics: Vec<AgentSessionRuntimeDiagnostic>,
}

/// `createAgentSessionServices`: settings and models from the agent dir.
pub fn create_agent_session_services(
    cwd: PathBuf,
    auth: Arc<dyn AuthLookup + Send + Sync>,
    resource_loader: Arc<dyn ResourceLoader>,
) -> AgentSessionServices {
    let agent_dir = hoocode_code_paths::agent_dir();
    let settings = SettingsManager::create(&cwd, &agent_dir);
    let model_registry = ModelRegistry::create(agent_dir.join("models.json"));
    AgentSessionServices {
        cwd,
        agent_dir,
        auth,
        settings: Arc::new(Mutex::new(settings)),
        model_registry: Arc::new(model_registry),
        resource_loader,
        diagnostics: Vec::new(),
    }
}

/// `noTools`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoTools {
    /// No tools at all (`--no-tools`).
    All,
    /// No built-in tools active; extension and SDK tools stay.
    Builtin,
}

/// `CreateAgentSessionFromServicesOptions` (+ the hoocode-only hooks).
#[derive(Default)]
pub struct CreateAgentSessionOptions {
    /// Default: restored from the session, else the `defaultProvider` /
    /// `defaultModel` settings when auth is configured.
    pub model: Option<Model>,
    pub thinking_level: Option<ThinkingLevel>,
    /// The scope to cycle through and list to subagents (`scopedModels`, or
    /// `--models` for the run).
    pub scoped_models: Vec<ResolvedScoped>,
    /// Tool allowlist (`--tools`).
    pub tools: Option<Vec<String>>,
    pub no_tools: Option<NoTools>,
    pub disallowed_tools: Option<Vec<String>>,
    pub custom_tools: Vec<ToolDefinition>,
    /// Default: [`default_base_tools`].
    pub base_tools: Option<BaseTools>,
    /// The session's background shell jobs (`enableBackgroundShell`). Ignored
    /// when `base_tools` is set.
    pub background_jobs: Option<JobRegistry>,
    pub extensions: Option<Arc<dyn ExtensionHooks>>,
    /// hoocode: the gate consulted before each tool call.
    pub permission_gate: Option<Arc<dyn PermissionGate>>,
    /// Default: the API registry's `stream_simple`.
    pub stream_fn: Option<SharedStreamFn>,
    /// Default: `startup`.
    pub session_start_event: Option<SessionStartEvent>,
    /// Session naming (RT-39); default `Off`.
    pub auto_name: crate::auto_name::AutoNameMode,
}

/// `CreateAgentSessionResult`.
pub struct CreatedAgentSession {
    pub session: AgentSession,
    /// Why the requested or restored model could not be used, if so.
    pub model_fallback_message: Option<String>,
}

/// `createAllToolDefinitions` for the default session: read, bash, edit,
/// write and CodeSearch with their settings.
pub fn default_base_tools(ctx: &BaseToolsContext<'_>) -> Vec<ToolDefinition> {
    default_base_tools_with_jobs(ctx, None)
}

/// [`default_base_tools`] for a session with background shell jobs: `Shell`
/// takes `run_in_background` and starts its jobs in `jobs`.
pub fn default_base_tools_with_jobs(
    ctx: &BaseToolsContext<'_>,
    jobs: Option<JobRegistry>,
) -> Vec<ToolDefinition> {
    default_base_tools_with_jobs_and_hook(ctx, jobs, None)
}

/// [`default_base_tools_with_jobs`], with a spawn hook for every Shell command (tier C, spec
/// D5): the hook adds the session's agent and helper-socket variables to the command's
/// environment. `None` leaves Shell commands unchanged.
pub fn default_base_tools_with_jobs_and_hook(
    ctx: &BaseToolsContext<'_>,
    jobs: Option<JobRegistry>,
    shell_spawn_hook: Option<hoocode_code_tool_bash::BashSpawnHook>,
) -> Vec<ToolDefinition> {
    let settings = ctx.settings;
    let read = ReadToolOptions {
        auto_resize_images: settings.image_auto_resize(),
        max_output_bytes: settings.tool_output_max_bytes() as usize,
        max_output_lines: settings.tool_output_max_lines() as usize,
        dedup_reads: settings.context_gc_enabled(),
        ..Default::default()
    };
    let bash = BashToolOptions {
        command_prefix: settings.shell_command_prefix(),
        shell_path: settings.shell_path(),
        spawn_hook: shell_spawn_hook,
        max_output_bytes: Some(settings.tool_output_max_bytes() as usize),
        max_output_lines: Some(settings.tool_output_max_lines() as usize),
        nice: settings.performance_bash_nice(),
        jobs,
        ..Default::default()
    };
    hoocode_code_tools::default_tool_definitions(
        ctx.cwd.to_path_buf(),
        hoocode_code_tools::permissions::PermissionPolicy::default(),
        read,
        bash,
    )
}

fn is_truthy_env_flag(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
}

/// `isInstallTelemetryEnabled`: `*_TELEMETRY`, else `enableInstallTelemetry`.
fn is_install_telemetry_enabled(settings: &SettingsManager) -> bool {
    match hoocode_code_paths::env_override("TELEMETRY") {
        Some(value) => is_truthy_env_flag(&value),
        None => settings.enable_install_telemetry(),
    }
}

/// `getAttributionHeaders`: OpenRouter app attribution when telemetry is on.
fn attribution_headers(
    model: &Model,
    settings: &SettingsManager,
) -> Option<std::collections::HashMap<String, String>> {
    if !is_install_telemetry_enabled(settings) {
        return None;
    }
    if model.provider == "openrouter" || model.base_url.contains("openrouter.ai") {
        return Some(
            [
                ("HTTP-Referer", "https://github.com/kolisachint/hoocode"),
                ("X-OpenRouter-Title", hoocode_code_paths::APP_NAME),
                ("X-OpenRouter-Categories", "cli-agent"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        );
    }
    None
}

type Headers = std::collections::HashMap<String, String>;

/// Attribution defaults, then the provider's (models.json) headers, then the
/// request's own: later layers win. `None` when there are none at all.
fn merge_request_headers(
    attribution: Option<Headers>,
    provider: Option<Headers>,
    request: Option<Headers>,
) -> Option<Headers> {
    if attribution.is_none() && provider.is_none() && request.is_none() {
        return None;
    }
    let mut headers = attribution.unwrap_or_default();
    headers.extend(provider.unwrap_or_default());
    headers.extend(request.unwrap_or_default());
    Some(headers)
}

const IMAGE_DISABLED: &str = "Image reading is disabled.";

/// `convertToLlm` with `images.blockImages`: images become a placeholder
/// (consecutive placeholders collapse). Read per call so changes apply live.
fn block_images(messages: Vec<Message>) -> Vec<Message> {
    let filter = |content: &mut Vec<Content>| {
        if !content.iter().any(|c| matches!(c, Content::Image(_))) {
            return;
        }
        let mut out: Vec<Content> = Vec::with_capacity(content.len());
        for block in content.drain(..) {
            let block = match block {
                Content::Image(_) => Content::text(IMAGE_DISABLED),
                other => other,
            };
            let is_placeholder = matches!(&block, Content::Text(t) if t.text == IMAGE_DISABLED);
            let prev_placeholder =
                matches!(out.last(), Some(Content::Text(t)) if t.text == IMAGE_DISABLED);
            if !(is_placeholder && prev_placeholder) {
                out.push(block);
            }
        }
        *content = out;
    };
    messages
        .into_iter()
        .map(|mut message| {
            match &mut message {
                Message::User(user) => {
                    if let hoocode_ai_types::UserContent::Blocks(blocks) = &mut user.content {
                        filter(blocks);
                    }
                }
                Message::ToolResult(result) => filter(&mut result.content),
                Message::Assistant(_) => {}
            }
            message
        })
        .collect()
}

fn to_ai_thinking_display(display: hoocode_code_settings::ThinkingDisplay) -> ThinkingDisplay {
    match display {
        hoocode_code_settings::ThinkingDisplay::Summarized => ThinkingDisplay::Summarized,
        hoocode_code_settings::ThinkingDisplay::Omitted => ThinkingDisplay::Omitted,
    }
}

fn to_agent_queue_mode(mode: hoocode_code_settings::QueueMode) -> hoocode_agent_core::QueueMode {
    match mode {
        hoocode_code_settings::QueueMode::All => hoocode_agent_core::QueueMode::All,
        hoocode_code_settings::QueueMode::OneAtATime => hoocode_agent_core::QueueMode::OneAtATime,
    }
}

fn parse_thinking_level(value: &str) -> Option<ThinkingLevel> {
    hoocode_code_settings::ThinkingLevelSetting::parse(value).map(ThinkingLevel::from)
}

/// The stream function of a session: resolves each request's auth (models.json keys and
/// headers), adds the attribution headers and the provider's retry and timeout settings, then
/// calls `base`. A caller's own `timeout_ms` and `max_retries` win over the settings, so a
/// request can ask for no retries (`Some(0)`) and keep its own timeout.
pub fn authorized_stream_fn(
    registry: Arc<ModelRegistry>,
    auth: Arc<dyn AuthLookup + Send + Sync>,
    settings: Arc<Mutex<SettingsManager>>,
    base: SharedStreamFn,
) -> SharedStreamFn {
    let stream_fn: SharedStreamFn =
        Arc::new(Box::new(move |model, context, mut stream_options| {
            let request_auth = registry
                .get_api_key_and_headers(&model, auth.as_ref())
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
            let (retry, attribution) = {
                let s = lock(&settings);
                (s.provider_retry_settings(), attribution_headers(&model, &s))
            };
            match request_auth.api_key {
                Some(key) => stream_options.api_key = Some(key),
                // An OAuth credential that vanished since the turn was checked:
                // say how to fix it rather than send an unauthenticated request.
                // An env API key still counts as auth, so the turn goes on.
                None if auth.is_oauth(&model.provider)
                    && hoocode_ai_env::get_env_api_key(&model.provider).is_none() =>
                {
                    return Err(format_auth_failed_message(&model.provider).into());
                }
                None => {}
            }
            stream_options.timeout_ms = stream_options.timeout_ms.or(retry.timeout_ms);
            stream_options.max_retries = stream_options.max_retries.or(retry.max_retries);
            stream_options.max_retry_delay_ms = stream_options
                .max_retry_delay_ms
                .or(Some(retry.max_retry_delay_ms));
            stream_options.headers = merge_request_headers(
                attribution,
                request_auth.headers,
                stream_options.headers.take(),
            );
            base(model, context, stream_options)
        }));
    stream_fn
}

/// `createAgentSession` over shared services.
pub fn create_agent_session(
    services: &AgentSessionServices,
    mut session_manager: SessionManager,
    options: CreateAgentSessionOptions,
) -> CreatedAgentSession {
    let settings = services.settings.clone();
    let registry = services.model_registry.clone();
    let auth = services.auth.clone();
    let has_auth = |model: &Model| registry.has_configured_auth(model, auth.as_ref());

    let existing = session_manager.build_context();
    let has_existing_session = !existing.messages.is_empty();
    let has_thinking_entry = session_manager
        .branch(None)
        .iter()
        .any(|e| matches!(e, FileEntry::ThinkingLevelChange { .. }));

    let mut model = options.model;
    let mut model_fallback_message = None;
    let mut model_fallbacks: Vec<Model> = Vec::new();
    if model.is_none() && has_existing_session {
        if let Some(restored) = &existing.model {
            model = registry
                .find(&restored.provider, &restored.model_id)
                .filter(|m| !m.is_media_only() && has_auth(m))
                .cloned();
            if model.is_none() {
                model_fallback_message = Some(format!(
                    "Could not restore model {}/{}",
                    restored.provider, restored.model_id
                ));
            }
        }
    }
    if model.is_none() {
        // findInitialModel: the settings default when it has auth, else the first
        // available known-provider default, else the first available model.
        // (hoocode also falls back to hoo-config.json `llm.default_provider` /
        // `default_model`; that file is not read by hoocode.)
        let (default_provider, default_model_id, default_thinking_level) = {
            let s = lock(&settings);
            (
                s.default_provider(),
                s.default_model(),
                s.default_thinking_level().map(ThinkingLevel::from),
            )
        };
        let source = RegistryWithAuth {
            registry: &registry,
            auth: auth.as_ref(),
        };
        let picked = find_initial_model(
            InitialModelOptions {
                is_continuing: has_existing_session,
                default_provider: default_provider.as_deref(),
                default_model_id: default_model_id.as_deref(),
                default_thinking_level,
                ..Default::default()
            },
            &source,
        )
        .ok()
        .and_then(|r| r.model);
        // Picked by hoocode, not by the user (no --model, no saved default
        // in use, no resumed model): keep the other defaults to fall back on.
        if let Some(chosen) = &picked {
            let is_saved_default = default_provider.as_deref() == Some(chosen.provider.as_str())
                && default_model_id.as_deref() == Some(chosen.id.as_str());
            // `--models` (a scope) is the user's choice too: no fallback.
            if !is_saved_default
                && model_fallback_message.is_none()
                && options.scoped_models.is_empty()
            {
                model_fallbacks = default_model_fallbacks(
                    &hoocode_code_models::ModelSource::available_models(&source),
                    chosen,
                );
            }
        }
        model = picked;
        match (&model, &mut model_fallback_message) {
            (None, message) => *message = Some(format_no_models_available_message()),
            (Some(m), Some(message)) => {
                message.push_str(&format!(". Using {}/{}", m.provider, m.id))
            }
            (Some(_), None) => {}
        }
    }

    let default_thinking = || {
        lock(&settings)
            .default_thinking_level()
            .map(ThinkingLevel::from)
            .unwrap_or(DEFAULT_THINKING_LEVEL)
    };
    let mut thinking_level = options.thinking_level;
    if thinking_level.is_none() && has_existing_session {
        thinking_level = Some(if has_thinking_entry {
            parse_thinking_level(&existing.thinking_level).unwrap_or(DEFAULT_THINKING_LEVEL)
        } else {
            default_thinking()
        });
    }
    let thinking_level = thinking_level.unwrap_or_else(default_thinking);
    let thinking_level = match &model {
        Some(model) => hoocode_ai_models::clamp_thinking_level(model, &thinking_level),
        None => ThinkingLevel::Off,
    };

    let initial_active: Vec<String> = DEFAULT_ACTIVE_TOOL_NAMES.map(String::from).to_vec();
    let allowed_tool_names = options
        .tools
        .clone()
        .or_else(|| (options.no_tools == Some(NoTools::All)).then(Vec::new));
    let initial_active_tool_names = match (&options.tools, options.no_tools) {
        (Some(tools), _) => tools.clone(),
        (None, Some(_)) => Vec::new(),
        (None, None) => initial_active,
    };

    // convertToLlm: harness messages to LLM messages, then blocked images.
    let convert_settings = settings.clone();
    let convert_to_llm: ConvertToLlmFn = Arc::new(move |messages: Vec<AgentMessage>| {
        let converted = hoocode_agent_harness::messages::convert_to_llm(&messages);
        if !lock(&convert_settings).block_images() {
            return Ok(converted);
        }
        Ok(block_images(converted))
    });

    // Context GC on the outgoing copy, with latched budget pressure measured
    // against the agent's current model. Stubs are committed in batches (see
    // `ContextGc`) so the provider's prompt cache keeps its prefix.
    let agent_slot: Arc<OnceLock<Weak<Agent>>> = Arc::new(OnceLock::new());
    let gc_settings = settings.clone();
    let gc_cwd = services.cwd.clone();
    let gc_agent = agent_slot.clone();
    let latch = Mutex::new(hoocode_code_tools_fs::BudgetPressureLatch::new());
    let gc = Mutex::new(hoocode_code_tools_fs::ContextGc::new());
    let transform_context: TransformContextFn = Arc::new(move |messages, _signal| {
        if !lock(&gc_settings).context_gc_enabled() {
            return Ok(messages);
        }
        let context_window = gc_agent
            .get()
            .and_then(Weak::upgrade)
            .map_or(0, |agent| agent.with_state(|s| s.model.context_window));
        let tokens = hoocode_agent_compaction::estimate_context_tokens(&messages).tokens;
        let budget_pressure = lock(&latch).update(tokens, context_window);
        let options = hoocode_code_tools_fs::ContextGcOptions {
            cwd: gc_cwd.clone(),
            budget_pressure,
        };
        let stubbed = lock(&gc).apply(&messages, &options);
        Ok(stubbed.unwrap_or(messages))
    });
    // A background shell job that finished is told to the model at the end of the
    // next model call's messages (not kept in the transcript). See `JobNotices`.
    let background_jobs = options.background_jobs.clone();
    let job_notices = background_jobs
        .clone()
        .map(|jobs| Arc::new(JobNotices::new(jobs)));
    let transform_context: TransformContextFn = match job_notices.clone() {
        None => transform_context,
        Some(notices) => {
            let base = transform_context;
            Arc::new(move |messages, signal| {
                let mut messages = base(messages, signal)?;
                for info in notices.for_call(&messages) {
                    messages.push(AgentMessage::User(hoocode_ai_types::UserMessage {
                        content: vec![Content::text(completion_notice(&info))].into(),
                        timestamp: hoocode_ai_types::now_ms(),
                    }));
                }
                Ok(messages)
            })
        }
    };

    // Resolve auth per request (models.json keys and headers, attribution).
    let base_stream = options
        .stream_fn
        .unwrap_or_else(|| Arc::new(Box::new(hoocode_ai_registry::stream_simple)));
    let stream_fn = authorized_stream_fn(
        registry.clone(),
        auth.clone(),
        settings.clone(),
        base_stream,
    );

    let (
        steering_mode,
        follow_up_mode,
        transport,
        budgets,
        display,
        max_retry_delay_ms,
        max_parallel,
    ) = {
        let s = lock(&settings);
        (
            s.steering_mode(),
            s.follow_up_mode(),
            s.transport(),
            s.thinking_budgets(),
            s.thinking_display(),
            s.provider_retry_settings().max_retry_delay_ms,
            s.performance_max_parallel_tools() as usize,
        )
    };
    let placeholder_model = Agent::new().state().model;
    let agent = Arc::new(Agent::with_options(AgentOptions {
        initial_state: Some(AgentState {
            system_prompt: String::new(),
            model: model.clone().unwrap_or(placeholder_model),
            thinking_level: thinking_level.clone(),
            tools: AgentTools::new(vec![]),
            messages: Vec::new(),
            is_streaming: false,
            streaming_message: None,
            pending_tool_calls: Default::default(),
            error_message: None,
        }),
        convert_to_llm: Some(convert_to_llm),
        transform_context: Some(transform_context),
        stream_fn: Some(stream_fn),
        session_id: Some(session_manager.session_id().to_string()),
        steering_mode: Some(to_agent_queue_mode(steering_mode)),
        follow_up_mode: Some(to_agent_queue_mode(follow_up_mode)),
        transport: Some(transport),
        thinking_budgets: budgets,
        thinking_display: display.map(to_ai_thinking_display),
        max_retry_delay_ms: Some(max_retry_delay_ms),
        max_parallel_tools: Some(max_parallel),
        permission_gate: options.permission_gate,
        ..Default::default()
    }));
    let _ = agent_slot.set(Arc::downgrade(&agent));

    if has_existing_session {
        agent.set_messages(existing.messages);
        if !has_thinking_entry {
            session_manager
                .append_thinking_level_change(crate::session::thinking_level_str(&thinking_level));
        }
    } else {
        if let Some(model) = &model {
            session_manager.append_model_change(&model.provider, &model.id);
        }
        session_manager
            .append_thinking_level_change(crate::session::thinking_level_str(&thinking_level));
    }

    let session = AgentSession::new(AgentSessionConfig {
        agent,
        session_manager,
        settings,
        cwd: services.cwd.clone(),
        scoped_models: options.scoped_models,
        resource_loader: services.resource_loader.clone(),
        custom_tools: options.custom_tools,
        model_registry: registry,
        auth,
        initial_active_tool_names: Some(initial_active_tool_names),
        allowed_tool_names,
        disallowed_tool_names: options.disallowed_tools,
        base_tools: options.base_tools.unwrap_or_else(|| match background_jobs {
            None => BaseTools::Factory(Arc::new(default_base_tools)),
            Some(jobs) => BaseTools::Factory(Arc::new(move |ctx| {
                default_base_tools_with_jobs(ctx, Some(jobs.clone()))
            })),
        }),
        extensions: options.extensions,
        session_start_event: options.session_start_event,
        auto_name: options.auto_name,
    });
    session.set_model_fallbacks(model_fallbacks);
    // The interactive app wakes an idle agent from the same notices (`job_wake_pending`).
    if let Some(notices) = job_notices {
        session.set_job_notices(notices);
    }
    CreatedAgentSession {
        session,
        model_fallback_message,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The completion notices of background shell jobs. Each is handed to the model
/// once, on the model call after the job finishes. A notice counts as delivered
/// when a reply that did not fail comes after that call; until then it is queued
/// again, so a failed or aborted request (or one that got no reply) does not lose it.
pub struct JobNotices {
    jobs: JobRegistry,
    state: Mutex<NoticeState>,
}

#[derive(Default)]
struct NoticeState {
    /// Finished jobs not yet handed to a model call, in finish order.
    queued: Vec<JobInfo>,
    /// The last call's notices, and the transcript length that call was made from.
    in_flight: Option<(usize, Vec<JobInfo>)>,
}

impl JobNotices {
    pub fn new(jobs: JobRegistry) -> Self {
        Self {
            jobs,
            state: Mutex::new(NoticeState::default()),
        }
    }

    /// The notices for the model call about to run on `messages`.
    pub fn for_call(&self, messages: &[AgentMessage]) -> Vec<JobInfo> {
        let mut st = lock(&self.state);
        if let Some((from, notices)) = st.in_flight.take() {
            if !replied_since(messages, from) {
                st.queued.splice(0..0, notices);
            }
        }
        st.queued.extend(self.jobs.take_completions());
        let notices = std::mem::take(&mut st.queued);
        if !notices.is_empty() {
            st.in_flight = Some((messages.len(), notices.clone()));
        }
        notices
    }

    /// Whether a finished job is worth waking an idle agent for: one that ended
    /// on its own and is not yet announced. A job the model or the user killed
    /// is not news worth a turn; its notice waits for the next call. Nothing is
    /// taken: the wake prompt's own model call carries the notices
    /// ([`for_call`](Self::for_call)), so a completion reaches the model once
    /// and a wake that fails before any model call loses nothing.
    pub fn wake_pending(&self) -> bool {
        let st = lock(&self.state);
        st.queued
            .iter()
            .chain(self.jobs.peek_completions().iter())
            .any(|info| info.state != JobState::Killed)
    }
}

/// Whether the transcript has a reply after index `from` that did not fail. A
/// transcript shorter than `from` was rewritten (compaction) after the call, so
/// the call went through.
fn replied_since(messages: &[AgentMessage], from: usize) -> bool {
    messages.len() < from
        || messages[from..].iter().any(|m| {
            matches!(
                m,
                AgentMessage::Assistant(reply)
                    if !matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted)
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_ai_types::{
        Context, ImageContent, SimpleStreamOptions, TextContent, ToolResultMessage, UserMessage,
    };

    fn image() -> Content {
        Content::Image(ImageContent {
            data: "ZmFrZQ==".into(),
            media_type: "image/png".into(),
        })
    }

    #[test]
    fn blocked_images_become_one_placeholder_per_run() {
        let messages = vec![
            Message::User(UserMessage {
                content: vec![
                    Content::text("look"),
                    image(),
                    image(),
                    Content::text("x"),
                    image(),
                ]
                .into(),
                timestamp: 0,
            }),
            Message::ToolResult(ToolResultMessage {
                duration_ms: None,
                content: vec![image()],
                ..Default::default()
            }),
        ];
        let out = block_images(messages);
        let texts = |c: &[Content]| -> Vec<String> {
            c.iter()
                .map(|b| match b {
                    Content::Text(TextContent { text, .. }) => text.clone(),
                    _ => "<other>".into(),
                })
                .collect()
        };
        let Message::User(user) = &out[0] else {
            panic!()
        };
        assert_eq!(
            texts(&user.content.blocks()),
            ["look", IMAGE_DISABLED, "x", IMAGE_DISABLED]
        );
        let Message::ToolResult(result) = &out[1] else {
            panic!()
        };
        assert_eq!(texts(&result.content), [IMAGE_DISABLED]);
    }

    #[test]
    fn truthy_env_flags() {
        for v in ["1", "true", "TRUE", "yes", "Yes"] {
            assert!(is_truthy_env_flag(v));
        }
        for v in ["", "0", "no", "on"] {
            assert!(!is_truthy_env_flag(v));
        }
    }

    // Ports of `coding-agent/test/sdk-openrouter-attribution.test.ts`
    // (the TS drives the same logic through `createAgentSession`'s streamFn).

    fn model(provider: &str, base_url: &str) -> Model {
        Model {
            id: format!("{provider}-test-model"),
            name: format!("{provider} Test Model"),
            api: "openai-completions".into(),
            provider: provider.into(),
            base_url: base_url.into(),
            reasoning: false,
            thinking_level_map: None,
            input: vec!["text".into()],
            cost: Default::default(),
            context_window: 128_000,
            max_tokens: 4096,
            headers: None,
            compat: None,
        }
    }

    fn telemetry(enabled: bool) -> SettingsManager {
        let mut settings = serde_json::Map::new();
        settings.insert("enableInstallTelemetry".into(), enabled.into());
        SettingsManager::in_memory(settings)
    }

    fn assert_default_attribution(headers: Option<Headers>) {
        let h = headers.expect("attribution headers");
        assert_eq!(h["HTTP-Referer"], "https://github.com/kolisachint/hoocode");
        assert_eq!(h["X-OpenRouter-Title"], hoocode_code_paths::APP_NAME);
        assert_eq!(h["X-OpenRouter-Categories"], "cli-agent");
    }

    #[test]
    fn adds_default_attribution_headers_for_openrouter_models() {
        let m = model("openrouter", "https://openrouter.ai/api/v1");
        assert_default_attribution(attribution_headers(&m, &telemetry(true)));
    }

    /// The caller's `max_retries: Some(0)` and its `timeout_ms` reach the base stream: the
    /// settings' defaults fill only what the caller left unset.
    #[test]
    fn authorized_stream_keeps_the_callers_retry_and_timeout() {
        struct NoKeys;
        impl AuthLookup for NoKeys {
            fn api_key(&self, _provider: &str) -> Option<String> {
                None
            }
        }
        let seen = Arc::new(Mutex::new(None));
        let sink = seen.clone();
        let base: SharedStreamFn = Arc::new(Box::new(move |_model, _context, options| {
            *sink.lock().unwrap() = Some((options.max_retries, options.timeout_ms));
            Err("stop before any request".into())
        }));
        let stream = authorized_stream_fn(
            Arc::new(ModelRegistry::in_memory()),
            Arc::new(NoKeys),
            Arc::new(Mutex::new(telemetry(false))),
            base,
        );
        let options = SimpleStreamOptions {
            max_retries: Some(0),
            timeout_ms: Some(5000),
            ..Default::default()
        };
        let context = Context::new(String::new(), Vec::new(), Vec::new());
        let model = model("openai", "https://api.example.test");
        assert!(stream(model, context, options).is_err());
        assert_eq!(*seen.lock().unwrap(), Some((Some(0), Some(5000))));
    }

    #[test]
    fn no_attribution_headers_when_telemetry_is_disabled() {
        let m = model("openrouter", "https://openrouter.ai/api/v1");
        assert_eq!(attribution_headers(&m, &telemetry(false)), None);
    }

    #[test]
    fn adds_attribution_headers_for_custom_providers_routed_through_openrouter() {
        let m = model("custom-openrouter", "https://openrouter.ai/api/v1");
        assert_default_attribution(attribution_headers(&m, &telemetry(true)));
    }

    #[test]
    fn provider_and_request_headers_override_the_defaults() {
        let m = model("openrouter", "https://openrouter.ai/api/v1");
        let map = |pairs: &[(&str, &str)]| -> Headers {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let h = merge_request_headers(
            attribution_headers(&m, &telemetry(true)),
            Some(map(&[
                ("HTTP-Referer", "https://provider.example"),
                ("X-OpenRouter-Categories", "provider-category"),
            ])),
            Some(map(&[("X-OpenRouter-Title", "request-title")])),
        )
        .unwrap();
        assert_eq!(h["HTTP-Referer"], "https://provider.example");
        assert_eq!(h["X-OpenRouter-Title"], "request-title");
        assert_eq!(h["X-OpenRouter-Categories"], "provider-category");
        assert_eq!(merge_request_headers(None, None, None), None);
    }
}
