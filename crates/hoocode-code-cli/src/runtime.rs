//! Runtime glue between the `hoocode` CLI and the agent namespace.
//!
//! This module builds an `Agent` from CLI arguments, wires up the default
//! coding tools, and dispatches to print or interactive mode. It is the
//! integration point that turns the previously stubbed CLI commands into
//! actual LLM-backed sessions.

use crate::args::Mode;
use crate::native_child;
use crate::native_tools::{self, NativeHolder};
use crate::plugin_live;
use crate::{Args, DiagnosticKind};
use hoocode_agent_types::{AgentEvent, AgentMessage, PermissionGate, ToolOrigin, ToolSelector};
use hoocode_ai_types::{Content, Model, ThinkingLevel};
use hoocode_app_server::{ModelEntry, ScopedInfo};
use hoocode_code_auth::AuthStorage;
use hoocode_code_permissions::{ApprovalChannel, HeadlessClearanceRelay, HooPermissionGate};

use crate::print::{json_line, text_result, PrintMode};
use hoocode_code_agent_session::provider_health;
use hoocode_code_agent_session::{
    create_agent_session, AgentSession, AgentSessionEvent, AgentSessionRuntime,
    AgentSessionRuntimeDiagnostic, AgentSessionServices, AutoNameMode, BaseTools, BaseToolsFactory,
    CreateAgentSessionOptions, CreatedRuntime, DefaultResources, PromptOptions, SessionStartEvent,
};
use hoocode_code_models::{
    clamp_effort, match_scoped_model, parse_thinking_level, resolve_cli_model, resolve_model_scope,
    resolve_scoped_models, AuthLookup, ModelRegistry, ResolvedScoped,
};
use hoocode_code_resources::DefaultResourceLoaderOptions;
use hoocode_code_session::SessionManager;
use hoocode_code_settings::{ScopedModel as ScopedEntry, SettingsManager};
use hoocode_code_tool_api::ToolDefinition;
use hoocode_code_tool_image::video::{
    create_video_tool_definition, FindVideoModel, ResolveVideoModel, Timing, VideoToolOptions,
};
use hoocode_code_tool_image::{
    create_image_tool_definition, ImageHealth, ImageLimit, ImageStreamFn, ImageToolOptions,
    ResolveImageModel,
};
use std::io::Write;
use std::sync::{Arc, Mutex};

/// Error type for runtime operations.
#[derive(Debug)]
pub enum RuntimeError {
    Setup(String),
    Agent(String),
    Print(crate::print::PrintError),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuntimeError::Setup(e) => write!(f, "setup error: {}", e),
            RuntimeError::Agent(e) => write!(f, "agent error: {}", e),
            RuntimeError::Print(e) => write!(f, "print error: {}", e),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<crate::print::PrintError> for RuntimeError {
    fn from(e: crate::print::PrintError) -> Self {
        RuntimeError::Print(e)
    }
}

impl From<Box<dyn std::error::Error + Send + Sync>> for RuntimeError {
    fn from(e: Box<dyn std::error::Error + Send + Sync>) -> Self {
        RuntimeError::Agent(e.to_string())
    }
}

impl From<std::io::Error> for RuntimeError {
    fn from(e: std::io::Error) -> Self {
        RuntimeError::Print(e.into())
    }
}

/// Register the built-in OAuth providers once (hoocode's registry starts with
/// them): `AuthStorage` refreshes tokens and the registry's `modifyModels` pass
/// look them up by id.
pub(crate) fn install_oauth_providers() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        hoocode_ai_oauth::install_builtin_oauth_providers(vec![
            Arc::new(hoocode_ai_oauth_anthropic::AnthropicOAuthProvider::default()),
            Arc::new(hoocode_ai_oauth_github_copilot::GitHubCopilotOAuthProvider::default()),
            Arc::new(hoocode_ai_oauth_google::GeminiCliOAuthProvider::default()),
            Arc::new(hoocode_ai_oauth_google::AntigravityOAuthProvider::default()),
            Arc::new(hoocode_ai_oauth_openai_codex::OpenAICodexOAuthProvider::default()),
        ]);
    });
}

/// `AuthStorage.create()` and `ModelRegistry.create(authStorage)`: built-ins plus
/// models.json, with the OAuth providers' `modifyModels` applied.
pub(crate) fn load_auth_and_registry() -> (Arc<AuthStorage>, ModelRegistry) {
    let auth = load_auth();
    let registry = load_registry(&auth);
    (auth, registry)
}

/// `AuthStorage.create()`.
fn load_auth() -> Arc<AuthStorage> {
    install_oauth_providers();
    Arc::new(AuthStorage::create(None))
}

/// `ModelRegistry.create(authStorage)`.
fn load_registry(auth: &Arc<AuthStorage>) -> ModelRegistry {
    let mut registry = match hoocode_code_models::default_models_json_path() {
        Some(path) => ModelRegistry::create(path),
        None => ModelRegistry::in_memory(),
    };
    registry.set_model_modifier(auth.model_modifier());
    registry
}

/// `AgentSessionRuntimeDiagnostic` (errors and warnings; main.ts reports them
/// after building the runtime and exits on an error).
pub(crate) type Diagnostics = Vec<(DiagnosticKind, String)>;

/// `reportDiagnostics`.
fn report_diagnostics(
    err: &mut dyn Write,
    color: bool,
    diagnostics: &Diagnostics,
) -> std::io::Result<()> {
    for (kind, message) in diagnostics {
        let line = match kind {
            DiagnosticKind::Error => crate::red(color, &format!("Error: {message}")),
            DiagnosticKind::Warning => {
                let text = format!("Warning: {message}");
                if color {
                    format!("\x1b[33m{text}\x1b[39m")
                } else {
                    text
                }
            }
        };
        writeln!(err, "{line}")?;
    }
    Ok(())
}

/// Model choices from the flags (`buildSessionOptions` in main.ts).
#[derive(Default)]
struct ModelOptions {
    model: Option<Model>,
    thinking_level: Option<ThinkingLevel>,
    scoped_models: Vec<ResolvedScoped>,
}

/// `buildSessionOptions`' model part: `--model` (with `--provider`, `provider/`
/// and `:thinking` shorthands), else the saved default when it is in the
/// `--models` scope, else the first scoped model; `--thinking` wins.
fn model_options(
    args: &Args,
    scoped_models: Vec<ResolvedScoped>,
    has_existing_session: bool,
    registry: &ModelRegistry,
    settings: &SettingsManager,
    diagnostics: &mut Diagnostics,
) -> ModelOptions {
    let mut options = ModelOptions::default();
    if let Some(cli_model) = args.model.as_deref() {
        // An image- or video-only model is never a chat model.
        let chat: Vec<Model> = registry
            .get_all()
            .iter()
            .filter(|m| !m.is_media_only())
            .cloned()
            .collect();
        let resolved = resolve_cli_model(args.provider.as_deref(), Some(cli_model), &chat);
        if let Some(warning) = resolved.warning {
            diagnostics.push((DiagnosticKind::Warning, warning));
        }
        if let Some(error) = resolved.error {
            diagnostics.push((DiagnosticKind::Error, error));
        }
        if let Some(model) = resolved.model {
            options.model = Some(model);
            if args.thinking.is_none() {
                options.thinking_level = resolved.thinking_level;
            }
        }
    }

    if options.model.is_none() && !scoped_models.is_empty() && !has_existing_session {
        let saved = settings
            .default_provider()
            .zip(settings.default_model())
            .and_then(|(p, m)| registry.find(&p, &m).cloned());
        let chosen = saved
            .and_then(|saved| {
                scoped_models
                    .iter()
                    .find(|sm| sm.model.provider == saved.provider && sm.model.id == saved.id)
            })
            .unwrap_or(&scoped_models[0]);
        options.model = Some(chosen.model.clone());
        if args.thinking.is_none() {
            options.thinking_level = chosen
                .effort
                .clone()
                .map(|level| clamp_effort(level, &chosen.model));
        }
    }

    if let Some(level) = &args.thinking {
        options.thinking_level = Some(level.clone());
    }
    options.scoped_models = scoped_models;
    options
}

/// Whether a `scopedModels` entry is part of the chat scope. An `image: only` or `video` entry
/// is not: it is the media model alone, so a list of only those means no scope (all models).
fn is_chat_entry(entry: &ScopedEntry) -> bool {
    entry.is_chat()
}

/// The `--models` patterns as the run's scope entries, in flag order.
fn cli_scope_entries(patterns: &[String]) -> Vec<ScopedEntry> {
    patterns.iter().map(|p| cli_scope_entry(p)).collect()
}

/// One `--models` pattern as a scope entry (decision 13): `id` or `id:effort`,
/// with no category. A suffix that is not a thinking level stays in the id.
fn cli_scope_entry(pattern: &str) -> ScopedEntry {
    let (model, effort) = match pattern.rsplit_once(':') {
        Some((model, level)) if parse_thinking_level(level).is_some() => {
            (model.to_string(), Some(level.to_string()))
        }
        _ => (pattern.to_string(), None),
    };
    ScopedEntry {
        model,
        effort,
        category: None,
        alias: None,
        image: None,
        video: None,
    }
}

/// `--models` replaces `scopedModels` for this run only (decision 13). It is
/// layered in memory, so `global_settings()` and the settings file are unchanged, and
/// the saved image tag is kept (see [`SettingsManager::apply_models_flag`]). The
/// subagents read their settings from disk and do not see this layer.
fn apply_models_flag(settings: &mut SettingsManager, patterns: &[String]) {
    settings.apply_models_flag(cli_scope_entries(patterns));
}

/// The run's scope (`scopedModels`, or the `--models` override) resolved
/// against the models with auth. Patterns that match nothing warn, as
/// `resolveModelScope` did.
fn resolve_run_scope(
    settings: &SettingsManager,
    registry: &ModelRegistry,
    auth: &dyn AuthLookup,
    diagnostics: &mut Diagnostics,
) -> Vec<ResolvedScoped> {
    let entries: Vec<ScopedEntry> = settings
        .scoped_models()
        .unwrap_or_default()
        .into_iter()
        .filter(is_chat_entry)
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let available: Vec<Model> = registry.get_available(auth).into_iter().cloned().collect();
    for entry in &entries {
        let scope = resolve_model_scope(std::slice::from_ref(&entry.model), &available);
        // resolveModelScope warns straight to stderr, before the diagnostics.
        diagnostics.extend(
            scope
                .warnings
                .into_iter()
                .map(|w| (DiagnosticKind::Warning, w)),
        );
    }
    resolve_scoped_models(&entries, &available)
}

/// `--skill` / `--prompt-template` / `--slash-command` values (`resolveCliPaths`):
/// local paths against the cwd, package sources as given.
fn resolve_cli_paths(cwd: &std::path::Path, paths: &Option<Vec<String>>) -> Vec<String> {
    let cwd = cwd.to_string_lossy();
    paths
        .iter()
        .flatten()
        .map(|value| {
            if hoocode_code_paths::is_local_path(value) {
                hoocode_code_resources::node_path::resolve(&cwd, value)
            } else {
                value.clone()
            }
        })
        .collect()
}

/// The `DefaultResourceLoader` main.ts builds: CLI resource paths, the built-in
/// skills (last, so a user's skill of the same name wins), and the light preset
/// (no skills or context files, the terse system prompt).
fn resource_loader(
    args: &Args,
    light: bool,
    cwd: &std::path::Path,
    agent_dir: &std::path::Path,
    settings: &Arc<Mutex<SettingsManager>>,
    plugins: &hoocode_code_plugins::PluginSet,
) -> DefaultResources {
    let no_skills = args.no_skills == Some(true) || light;
    let agent_dir_str = agent_dir.to_string_lossy().into_owned();
    // A plugin's skills are skills: none in light mode or with --no-skills. Its MCP servers are
    // separate (see attach_mcp).
    let plugin_skill_paths = if no_skills {
        Vec::new()
    } else {
        plugins.skill_entries()
    };
    // A `/plugin` change reaches the next reload through this: the current plugins, read each
    // time (see `load_session_plugins` and `hoocode_code_plugins::set_current`).
    let plugin_source: hoocode_code_resources::resource_loader::PluginSource =
        Arc::new(move || {
            if no_skills {
                return Vec::new();
            }
            hoocode_code_plugins::current().skill_entries()
        });
    // A plugin skill's allowed-tools is never honoured: the gate drops it with a warning. It
    // needs the plugin skill folders to tell a plugin skill from any other; both are read when
    // a skill is loaded, so a newly installed plugin is covered too.
    let gate_allowed_tools: Box<
        dyn Fn(hoocode_code_resources::LoadSkillsResult) -> hoocode_code_resources::LoadSkillsResult
            + Send
            + Sync,
    > = Box::new(move |result| {
        let plugin_skill_dirs: Vec<std::path::PathBuf> = hoocode_code_plugins::current()
            .plugins
            .iter()
            .flat_map(|plugin| plugin.skill_dirs.iter().cloned())
            .collect();
        hoocode_code_plugins::skills::ignore_allowed_tools(result, &plugin_skill_dirs)
    });
    let mut skill_paths = resolve_cli_paths(cwd, &args.skills);
    if !no_skills {
        let gate = hoocode_code_resources::builtin_skills::BuiltinSkillGate {
            enable_plugin_tools: plugin_tools_enabled(
                args,
                &settings.lock().unwrap_or_else(|e| e.into_inner()),
            ),
        };
        skill_paths.extend(hoocode_code_resources::builtin_skills::builtin_skill_paths(
            gate,
            &agent_dir_str,
        ));
    }
    // main.ts: `systemPrompt: parsed.systemPrompt ?? (lightMode ? LIGHT_SYSTEM_PROMPT : undefined)`
    let in_subagent = hoocode_code_subagents::depth::current_subagent_depth(
        &hoocode_code_subagents::depth::ProcessEnv,
    ) > 0;
    let system_prompt = args
        .system_prompt
        .clone()
        .map(|body| child_system_prompt(body, in_subagent))
        .or_else(|| light.then(|| hoocode_code_prompts::LIGHT_SYSTEM_PROMPT.to_string()));
    DefaultResources::loaded(DefaultResourceLoaderOptions {
        cwd: cwd.to_string_lossy().into_owned(),
        agent_dir: agent_dir_str,
        settings: Some(settings.clone()),
        additional_skill_paths: skill_paths,
        additional_prompt_template_paths: resolve_cli_paths(cwd, &args.prompt_templates),
        additional_slash_command_paths: resolve_cli_paths(cwd, &args.slash_commands),
        plugin_skill_paths,
        plugin_source: Some(plugin_source),
        skills_override: Some(gate_allowed_tools),
        no_skills,
        no_prompt_templates: args.no_prompt_templates == Some(true),
        no_slash_commands: args.no_slash_commands == Some(true),
        no_context_files: args.no_context_files == Some(true) || light,
        system_prompt,
        ..Default::default()
    })
}

/// The plugins for this session (`docs/design/plugins.md`). Their problems join `diagnostics`,
/// one line each, like the other resource diagnostics.
fn load_session_plugins(
    cwd: &std::path::Path,
    diagnostics: &mut Diagnostics,
) -> hoocode_code_plugins::PluginSet {
    let trust = hoocode_code_plugins::load_default_trust();
    let set = hoocode_code_plugins::load_plugins(&hoocode_code_plugins::LoadOptions::new(
        cwd.to_path_buf(),
        &trust,
    ));
    for d in &set.diagnostics {
        let kind = match d.severity {
            hoocode_code_plugins::Severity::Error => DiagnosticKind::Error,
            hoocode_code_plugins::Severity::Warning => DiagnosticKind::Warning,
        };
        let label = match &d.plugin {
            Some(name) => format!("plugin {name}"),
            None => d.path.display().to_string(),
        };
        diagnostics.push((kind, format!("{label}: {}", d.message)));
    }
    hoocode_code_plugins::set_current(set.clone());
    set
}

/// Extension-registered tools in hoocode, SDK tools here: AskUserQuestion always
/// (the options pane in interactive mode; elsewhere it says there is no UI),
/// the Cron tools in interactive mode only (the TUI is what fires them),
/// TodoWrite with `--enable-todowrite` or the `enableTodoWrite` setting.
fn custom_tools(
    args: &Args,
    settings: &SettingsManager,
    cwd: &std::path::Path,
    interactive: bool,
    jobs: Option<&hoocode_code_tool_bash::JobRegistry>,
    ask_host: Option<Arc<dyn hoocode_code_tools_optin::AskOptionsHost>>,
) -> Vec<ToolDefinition> {
    let ask_host: Arc<dyn hoocode_code_tools_optin::AskOptionsHost> = match ask_host {
        Some(host) => host,
        None if interactive => Arc::new(hoocode_code_tui_app::dialog_bridge::TuiAskOptionsHost),
        None => Arc::new(hoocode_code_tools_optin::NoUi),
    };
    let mut tools = vec![hoocode_code_tools_optin::create_ask_options_tool_definition(ask_host)];
    // hoocode-ts's `loop` extension registers the Cron tools after ask_options,
    // so the model sees them in that place. Only the
    // interactive TUI fires scheduled tasks (print, json, rpc and subagent runs
    // never tick the scheduler), so only it offers the tools: elsewhere a
    // CronCreate would be accepted and then never run.
    if interactive {
        tools.extend(hoocode_code_scheduler::create_cron_tool_definitions(cwd));
    }
    tools.extend(subagent_tools(args, settings, false, cwd));
    // SA-12: a detached session for a clean handover. Not in a detached run, a subagent tree,
    // or a task child.
    if crate::detached::session_spawn_registered(
        crate::detached::is_detached_run(),
        hoocode_code_subagents::depth::current_subagent_depth(
            &hoocode_code_subagents::depth::ProcessEnv,
        ),
        args.task_id.is_some(),
    ) {
        tools.push(crate::detached::create_session_spawn_tool_definition());
    }
    if args.task_id.is_none()
        && args
            .todo_write
            .unwrap_or_else(|| settings.enable_todo_write())
    {
        tools.push(hoocode_code_tools_optin::create_todo_write_tool_definition(
            hoocode_code_tools_optin::StoreRef::Global,
        ));
    }
    // Background shell jobs (`enableBackgroundShell`): the job tools. Shell itself takes
    // `run_in_background` through the session's base tools.
    if let Some(jobs) = jobs {
        tools.push(hoocode_code_tool_bash::create_shell_output_tool_definition(
            jobs.clone(),
        ));
        tools.push(hoocode_code_tool_bash::create_shell_kill_tool_definition(
            jobs.clone(),
        ));
    }
    // Plugin tools (`docs/design/plugins.md`, part 3): off by default, and never in a subagent.
    // A one-shot child has a task id; a warm worker has none but runs under a subagent depth
    // (its env is set by the pool). Its `--disallowed-tools` denies them too (pool.rs, warm.rs).
    let in_subagent = hoocode_code_subagents::depth::current_subagent_depth(
        &hoocode_code_subagents::depth::ProcessEnv,
    ) > 0;
    if args.task_id.is_none() && !in_subagent && plugin_tools_enabled(args, settings) {
        let default_scope = match settings.plugin_install_scope() {
            hoocode_code_settings::PluginInstallScope::Project => {
                hoocode_code_plugins::install::Scope::Project
            }
            _ => hoocode_code_plugins::install::Scope::User,
        };
        let host = hoocode_code_tools_optin::PluginToolHost {
            paths: hoocode_code_plugins::install::Paths::for_cwd(cwd),
            trust_path: hoocode_code_plugins::install::default_trust_path(),
            default_scope,
        };
        tools.extend(hoocode_code_tools_optin::create_plugin_tool_definitions(
            Arc::new(host),
        ));
    }
    tools
}

/// The session's background shell jobs (`enableBackgroundShell`). Logs go to
/// `<session>/jobs/` (the session file without `.jsonl`, as the subagent
/// transcripts do), or to a per-process folder for a session that is not saved.
fn background_job_registry(
    session_manager: &SessionManager,
    settings: &SettingsManager,
) -> hoocode_code_tool_bash::JobRegistry {
    let dir = match session_manager.session_file() {
        Some(file) => file.with_extension("").join("jobs"),
        None => std::env::temp_dir()
            .join("hoocode-jobs")
            .join(std::process::id().to_string()),
    };
    let jobs = hoocode_code_tool_bash::JobRegistry::new(
        dir,
        hoocode_code_tool_bash::LocalBashOperations::new(settings.shell_path())
            .with_nice(settings.performance_bash_nice()),
    );
    // The panel's Shell tab reads the jobs from the process-wide task store.
    jobs.set_task_rows(hoocode_code_task_store::task_store());
    jobs
}

/// Whether the plugin tools are on: `--enable-plugintools`, else the `enablePluginTools` setting
/// (off by default).
fn plugin_tools_enabled(args: &Args, settings: &SettingsManager) -> bool {
    args.enable_plugin_tools
        .unwrap_or_else(|| settings.enable_plugin_tools())
}

/// The `maxOutputTokens` setting, as the provider's env override. The Anthropic
/// provider reads `HOOCODE_MAX_OUTPUT_TOKENS` (`MAX_OUTPUT_TOKENS_ENV` in
/// `hoocode-ai-provider-anthropic`), and this crate does not depend on it. An
/// env value already set wins; children inherit the seeded value.
fn seed_output_token_env(settings: &SettingsManager) {
    // An env value that parses as a positive number wins. An empty or invalid
    // value is not a setting, so it must not shadow the `maxOutputTokens` setting.
    let env_is_valid = std::env::var("HOOCODE_MAX_OUTPUT_TOKENS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .is_some_and(|n| n > 0);
    if env_is_valid {
        return;
    }
    if let Some(n) = settings.max_output_tokens().filter(|n| *n >= 1.0) {
        std::env::set_var("HOOCODE_MAX_OUTPUT_TOKENS", (n.floor() as u64).to_string());
    }
}

/// main.ts's subagent block of `buildSessionOptions`: seed the tree-wide depth
/// cap, root and nested concurrency into the environment (a root only; descendants
/// inherit them), set or clear `--delegate-allow`, and decide whether this
/// process gets the Agent/AgentOutput tools (and warm workers, root only).
fn subagent_tools(
    args: &Args,
    settings: &SettingsManager,
    light: bool,
    cwd: &std::path::Path,
) -> Vec<ToolDefinition> {
    use hoocode_code_subagents::depth::{self, ProcessEnv, SubagentEnv};
    seed_output_token_env(settings);
    let is_subagent_child = args.task_id.is_some();
    if ProcessEnv.var(depth::SUBAGENT_MAX_DEPTH_ENV).is_none() {
        let cap = depth::resolve_max_subagent_depth(
            Some(
                args.max_subagent_depth
                    .unwrap_or_else(|| settings.max_subagent_depth()) as f64,
            ),
            &std::collections::HashMap::<String, String>::new(),
        );
        std::env::set_var(
            format!("HOOCODE_{}", depth::SUBAGENT_MAX_DEPTH_ENV),
            cap.to_string(),
        );
    }
    if ProcessEnv.var(depth::ROOT_CONCURRENCY_ENV).is_none() {
        let n = depth::resolve_root_concurrency(
            Some(settings.subagent_concurrency() as f64),
            &std::collections::HashMap::<String, String>::new(),
        );
        std::env::set_var(
            format!("HOOCODE_{}", depth::ROOT_CONCURRENCY_ENV),
            n.to_string(),
        );
    }
    if ProcessEnv.var(depth::NESTED_CONCURRENCY_ENV).is_none() {
        let n = depth::resolve_nested_concurrency(
            Some(settings.nested_subagent_concurrency() as f64),
            &std::collections::HashMap::<String, String>::new(),
        );
        std::env::set_var(
            format!("HOOCODE_{}", depth::NESTED_CONCURRENCY_ENV),
            n.to_string(),
        );
    }
    // --delegate-allow is authoritative: a restricted parent's scope never
    // leaks into a child that was not given its own.
    for prefix in hoocode_code_paths::ENV_PREFIXES {
        std::env::remove_var(format!("{prefix}{}", depth::DELEGATE_ALLOW_ENV));
    }
    if let Some(allow) = args.delegate_allow.as_ref().filter(|a| !a.is_empty()) {
        std::env::set_var(
            format!("HOOCODE_{}", depth::DELEGATE_ALLOW_ENV),
            allow.join(","),
        );
    }
    let enabled = args.subagent.unwrap_or_else(|| settings.enable_subagent());
    if !subagents_allowed(light, enabled, depth::can_spawn_subagent(None, &ProcessEnv)) {
        return Vec::new();
    }
    if !is_subagent_child
        && args
            .warm_subagents
            .unwrap_or_else(|| settings.warm_subagents())
    {
        std::env::set_var(
            format!(
                "HOOCODE_{}",
                hoocode_code_subagents::warm::WARM_SUBAGENTS_ENV
            ),
            "1",
        );
    }
    vec![
        hoocode_code_subagents::tools::create_task_tool_definition(cwd),
        hoocode_code_subagents::tools::create_task_output_tool_definition(),
    ]
}

/// The system prompt a subagent child runs with: its agent body, then the base
/// guidelines (card 9, 4f). A custom body replaces the default prompt, so without
/// this block a child would lose the base rules. A user's `--system-prompt` (and
/// light mode) is not a subagent body and is returned unchanged.
fn child_system_prompt(body: String, in_subagent: bool) -> String {
    if in_subagent {
        format!(
            "{body}\n\n{}",
            hoocode_code_prompts::base_guidelines_block()
        )
    } else {
        body
    }
}

/// Whether this process gets the Agent and AgentOutput tools, and so the
/// delegation block in its system prompt. One rule for both (card 9, 4e): off
/// in light mode, when subagents are disabled, and at the depth cap, where a
/// child has no Agent tool to delegate with.
fn subagents_allowed(light: bool, enabled: bool, can_spawn: bool) -> bool {
    !light && enabled && can_spawn
}

/// An env flag that is set to exactly `1`.
fn env_flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// The approval channel for a run without a UI. rpc fails closed. The one
/// exception is a warm worker (`WARM_WORKER_ENV`), whose stdio has no client to
/// answer: it stays open, unless its rpc parent was itself fail-closed
/// (`FAIL_CLOSED_ENV`), in which case it must not open what the parent denies.
/// print and json fail closed only when they run under a fail-closed rpc
/// process, so a json subagent cannot run what its rpc parent would have denied.
fn headless_approval_channel(
    mode: Option<Mode>,
    warm_worker: bool,
    inherited_fail_closed: bool,
) -> ApprovalChannel {
    let fail_closed = match mode {
        Some(Mode::Rpc) => !warm_worker || inherited_fail_closed,
        _ => inherited_fail_closed,
    };
    ApprovalChannel::Headless { fail_closed }
}

/// [`headless_approval_channel`] for this process, from its args and env.
fn headless_approval_channel_for(args: &Args) -> ApprovalChannel {
    headless_approval_channel(
        args.mode,
        env_flag(hoocode_code_permissions::WARM_WORKER_ENV),
        env_flag(hoocode_code_permissions::FAIL_CLOSED_ENV),
    )
}

/// Whether this process is a detached print run (SA-12): `HOOCODE_DETACHED` on a root
/// print run. A subagent child may inherit the variable, so it is excluded.
fn is_detached_print_run(args: &Args) -> bool {
    crate::detached::is_detached_run()
        && args.task_id.is_none()
        && !matches!(args.mode, Some(Mode::Json | Mode::Rpc))
}

/// The approval channel of a headless print or json run: a detached print run parks on the
/// calls that need approval, every other headless run is [`headless_approval_channel_for`].
fn print_approval_channel(args: &Args) -> ApprovalChannel {
    if is_detached_print_run(args) {
        ApprovalChannel::Detached
    } else {
        headless_approval_channel_for(args)
    }
}

/// The gate of the detached run's session, kept so the run can set its park handler once
/// the session exists (see [`build_permission_gate`]).
static DETACHED_PARK_GATE: std::sync::OnceLock<Arc<HooPermissionGate>> = std::sync::OnceLock::new();

/// Build the permission gate for the current CLI mode. Read-only tools are
/// hoocode's permission gate (hoo-core): per-mode hard rules always; prompts
/// for bash/write/edit/web tools when a UI can ask, and otherwise the headless
/// channel decides (see [`headless_approval_channel`]).
fn build_permission_gate(
    args: &Args,
    interactive: bool,
    cwd: &std::path::Path,
) -> Arc<dyn PermissionGate> {
    if !interactive && relays_clearance(args) {
        // A subagent child has no screen, so it asks its parent. Without the
        // relay (it is installed at startup) the headless channel decides.
        if let Some(relay) = hoocode_code_subagents::instance::clearance_relay() {
            return Arc::new(
                HooPermissionGate::new(cwd.to_path_buf(), ApprovalChannel::Ui, None)
                    .with_relay(relay),
            );
        }
    }
    let (channel, ui) = if interactive {
        (
            ApprovalChannel::Ui,
            Some(Arc::new(hoocode_code_tui_app::dialog_bridge::TuiPermissionUi) as _),
        )
    } else {
        (print_approval_channel(args), None)
    };
    let gate = Arc::new(HooPermissionGate::new(cwd.to_path_buf(), channel, ui));
    if channel == ApprovalChannel::Detached {
        let _ = DETACHED_PARK_GATE.set(gate.clone());
    }
    gate
}

/// Whether this process is a subagent child that asks its parent about the
/// calls that need approval (see `hoocode_code_subagents::clearance`): a json
/// run with a task id. Under a fail-closed rpc ancestor it asks nobody and
/// stays fail-closed, as the parent would deny it anyway.
fn relays_clearance(args: &Args) -> bool {
    args.mode == Some(Mode::Json)
        && args.task_id.as_deref().is_some_and(|id| !id.is_empty())
        && !env_flag(hoocode_code_permissions::FAIL_CLOSED_ENV)
}

/// Sets up a subagent child's end of the clearance relay: requests go out on
/// stdout, answers come in on stdin. It is also the relay of the child's own
/// subagents, so a grandchild's request reaches the screen through every
/// level. Must run before the session is built (its gate picks the relay up).
fn install_clearance_relay(args: &Args) {
    if !relays_clearance(args) {
        return;
    }
    let relay = hoocode_code_subagents::clearance::ChildRelay::new(
        Box::new(std::io::stdout()),
        SUBAGENT_HEARTBEAT,
    );
    relay.serve(std::io::BufReader::new(std::io::stdin()));
    hoocode_code_subagents::instance::set_clearance_relay(Some(relay));
}

/// A json or print run with subagents answers their clearance requests with
/// its own gate (`HeadlessClearanceRelay`), so a subagent's call gets the same
/// verdict the run gives its own calls. A subagent child relays upward instead
/// (`install_clearance_relay`), so it is skipped here.
fn install_headless_clearance_relay(args: &Args, cwd: &std::path::Path) {
    if relays_clearance(args) {
        return;
    }
    let relay = match print_approval_channel(args) {
        ApprovalChannel::Headless { fail_closed } => {
            HeadlessClearanceRelay::new(cwd.to_path_buf(), fail_closed)
        }
        ApprovalChannel::Detached => HeadlessClearanceRelay::detached(cwd.to_path_buf()),
        ApprovalChannel::Ui => return,
    };
    hoocode_code_subagents::instance::set_clearance_relay(Some(Arc::new(relay)));
}

/// RT-39: the naming mode a run gets. Off for a subagent child, a detached run
/// (`HOOCODE_DETACHED`), and any process nested in a subagent tree.
fn resolve_auto_name(requested: AutoNameMode, task_child: bool) -> AutoNameMode {
    let detached = std::env::var_os("HOOCODE_DETACHED").is_some();
    let nested = hoocode_code_subagents::depth::current_subagent_depth(
        &hoocode_code_subagents::depth::ProcessEnv,
    ) > 0;
    if detached || nested || task_child {
        AutoNameMode::Off
    } else {
        requested
    }
}

/// Build the session for a CLI run: the initial session manager, then the
/// `createRuntime` factory on it. Diagnostics are for the caller to report.
fn build_session(args: &Args, interactive: bool) -> (AgentSession, Diagnostics) {
    let auth = load_auth();
    let session_manager = initial_session_manager(args, interactive);
    let cwd = std::path::PathBuf::from(session_manager.cwd());
    let (session, _, diagnostics) = create_runtime(
        args,
        &auth,
        cwd,
        hoocode_code_paths::agent_dir(),
        session_manager,
        None,
        interactive,
        None,
        false,
        AutoNameMode::Headless,
    );
    (session, diagnostics)
}

/// The session manager a run starts on (`--session`, `--continue`, ...). A
/// session whose cwd is gone falls back to the startup cwd after asking
/// (interactive) or exits (otherwise). A session another process is writing
/// is refused (SA-12). `HOOCODE_DETACHED` turns on per-entry flush.
fn initial_session_manager(args: &Args, interactive: bool) -> SessionManager {
    let mut session_manager = open_initial_session_manager(args, interactive);
    if std::env::var_os("HOOCODE_DETACHED").is_some() {
        session_manager.set_flush_each_entry(true);
    }
    if let Some(error) = session_manager.lock_error() {
        let path = session_manager
            .session_file()
            .unwrap_or(std::path::Path::new(""));
        eprintln!(
            "Could not lock {}: {error}; another process could write it too.",
            path.display()
        );
    }
    // SA-12 follow view: interactive mode keeps this read-only manager and follows
    // the process that holds the session (`Mode::new`). Other modes refuse.
    if let Some(pid) = session_manager.lock_held_by().filter(|_| !interactive) {
        let path = session_manager
            .session_file()
            .unwrap_or(std::path::Path::new(""));
        let message = hoocode_code_session::session_in_use_message(pid, path);
        eprintln!("{}", crate::red(crate::Env::detect().color, &message));
        std::process::exit(1);
    }
    session_manager
}

fn open_initial_session_manager(args: &Args, interactive: bool) -> SessionManager {
    let settings = crate::load_settings();
    let startup_cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let env = crate::Env::detect();
    let session_dir = crate::session_flags::session_dir(args, &settings);
    let session_manager = crate::session_flags::create_session_manager(
        args,
        &startup_cwd.to_string_lossy(),
        session_dir.clone(),
        env,
        settings.theme().as_deref(),
    );
    let Some(issue) = hoocode_code_agent_session::runtime::get_missing_session_cwd_issue(
        &session_manager,
        &startup_cwd,
    ) else {
        return session_manager;
    };
    if !interactive {
        let message =
            hoocode_code_agent_session::runtime::RuntimeError::MissingSessionCwd(issue.clone())
                .to_string();
        eprintln!("{}", crate::red(env.color, &message));
        std::process::exit(1);
    }
    let Some(selected_cwd) = hoocode_code_tui_app::session_picker::prompt_for_missing_session_cwd(
        &issue,
        settings.theme().as_deref(),
        settings.show_hardware_cursor(),
        settings.clear_on_shrink(),
    ) else {
        std::process::exit(0);
    };
    SessionManager::open(
        issue.session_file.clone().unwrap_or_default(),
        session_dir,
        Some(selected_cwd),
    )
}

/// The `createRuntime` factory of main.ts: settings for the cwd, models.json,
/// the `--models` scope, the model from the flags (or `findInitialModel`
/// inside `create_agent_session`), `--api-key` as a runtime key for the chosen
/// provider, and the default or light tools. `auth` is shared across runtimes.
/// `is_app_server` turns tier C off (no native tools, no supervisor, no
/// host): app-server threads share one process with no per-session tier C state.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn create_runtime(
    args: &Args,
    auth: &Arc<AuthStorage>,
    cwd: std::path::PathBuf,
    agent_dir: std::path::PathBuf,
    session_manager: SessionManager,
    session_start_event: Option<SessionStartEvent>,
    interactive: bool,
    server_hooks: Option<hoocode_app_server::SessionHooks>,
    is_app_server: bool,
    auto_name: AutoNameMode,
) -> (AgentSession, AgentSessionServices, Diagnostics) {
    let mut settings = SettingsManager::create_default(&cwd);
    if let Some(patterns) = &args.models {
        apply_models_flag(&mut settings, patterns);
        // Subagents build their own SettingsManager from disk, so they need the
        // run-only scope through the subagent instance too. Their children get
        // `--model` explicitly and do not read it.
        hoocode_code_subagents::instance::set_scoped_models_override(Some(cli_scope_entries(
            patterns,
        )));
    }
    let registry = load_registry(auth);
    let mut diagnostics = Diagnostics::new();
    // A malformed permission rule refuses to start: a deny that does not parse would otherwise
    // deny nothing, silently. The check is per rule list, in every mode.
    let rules = hoocode_code_modes::config::read_merged_config(&cwd);
    for problem in hoocode_code_permissions::rule_errors(&rules) {
        diagnostics.push((
            DiagnosticKind::Error,
            format!("permission rule {problem}. Fix it in hoo-config.json (see docs/user/configuration.md)."),
        ));
    }
    // A bad setting value is ignored; say so at startup instead of silently.
    // A subagent child skips it: the parent already warned, and the line
    // would land in the child's stderr tail and its failure text.
    let settings_errors = settings.drain_errors();
    for e in settings_errors
        .into_iter()
        .filter(|_| args.task_id.is_none())
    {
        diagnostics.push((
            DiagnosticKind::Warning,
            format!("{} settings: {}", e.scope.as_str(), e.error),
        ));
    }
    let scoped_models = resolve_run_scope(&settings, &registry, auth.as_ref(), &mut diagnostics);
    let has_existing_session = !session_manager.build_context().messages.is_empty();
    let options = model_options(
        args,
        scoped_models,
        has_existing_session,
        &registry,
        &settings,
        &mut diagnostics,
    );

    if let Some(api_key) = &args.api_key {
        match &options.model {
            None => diagnostics.push((
                DiagnosticKind::Error,
                "--api-key requires a model to be specified via --model, --provider/--model, or --models"
                    .into(),
            )),
            Some(model) => auth.set_runtime_api_key(&model.provider, api_key),
        }
    }

    let plugins = load_session_plugins(&cwd, &mut diagnostics);
    let auto_name = if settings.auto_name_sessions() {
        resolve_auto_name(auto_name, args.task_id.is_some())
    } else {
        AutoNameMode::Off
    };
    let (session, services) = assemble_session(
        args,
        cwd,
        agent_dir,
        settings,
        registry,
        auth.clone(),
        session_manager,
        options,
        session_start_event,
        interactive,
        server_hooks,
        &plugins,
        &mut diagnostics,
        is_app_server,
        auto_name,
    );
    (session, services, diagnostics)
}

/// The concrete resource loader of the most recently assembled session: the
/// interactive listing reads skills, prompts and diagnostics from it (the
/// session only holds it as `dyn ResourceLoader`).
static LAST_RESOURCES: Mutex<Option<Arc<hoocode_code_agent_session::DefaultResources>>> =
    Mutex::new(None);

pub(crate) fn last_resources() -> Option<Arc<hoocode_code_agent_session::DefaultResources>> {
    LAST_RESOURCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Shut the session's tier C supervisor down (bounded): `hoocode/sessionEnding` to every
/// running helper, then kill. Called on every root session end (TUI, print, json, rpc),
/// after the session's own abort/dispose and before process exit. Without helpers (or with
/// the supervisor already shut down) this does nothing; `Drop` stays the fallback.
pub(crate) fn shutdown_native_blocking() {
    if let Some(holder) = native_tools::current() {
        async_runtime().block_on(holder.shutdown());
    }
}

/// The session over resolved parts. Light preset (`--light`, else the
/// `light` setting): the four light tools and the terse prompt.
#[allow(clippy::too_many_arguments)]
fn assemble_session(
    args: &Args,
    cwd: std::path::PathBuf,
    agent_dir: std::path::PathBuf,
    settings: SettingsManager,
    registry: ModelRegistry,
    auth: Arc<dyn AuthLookup + Send + Sync>,
    session_manager: SessionManager,
    model_options: ModelOptions,
    session_start_event: Option<SessionStartEvent>,
    interactive: bool,
    server_hooks: Option<hoocode_app_server::SessionHooks>,
    plugins: &hoocode_code_plugins::PluginSet,
    diagnostics: &mut Diagnostics,
    is_app_server: bool,
    auto_name: AutoNameMode,
) -> (AgentSession, AgentSessionServices) {
    let light = args.light.unwrap_or_else(|| settings.light());
    // The gate is built here, not at `create_agent_session`, so the plugin tools' network
    // calls can ask the same one (see `ext_tools`).
    // The app-server installs its own gate and `AskUserQuestion` host in its sessions.
    let (gate, ask_host) = match server_hooks {
        Some(hooks) => (hooks.gate, Some(hooks.ask)),
        None => (build_permission_gate(args, interactive, &cwd), None),
    };
    // Tier C native helpers (PL-18): one supervisor per root session, created here without
    // starting any process. The plugin source and the Shell env share it (see `native_tools`);
    // it is rebuilt when the plugin set changes and shut down when the session ends. A subagent
    // child builds no supervisor: its tier C tools run through the child-side state below.
    let in_subagent = args.task_id.is_some()
        || hoocode_code_subagents::depth::current_subagent_depth(
            &hoocode_code_subagents::depth::ProcessEnv,
        ) > 0;
    // App-server threads share one process across sessions with no per-session
    // tier C state (process-wide holder, hints and host): tier C stays off
    // there until that exists (no native tools, no supervisor, no host).
    // TODO(per-session-native): turn tier C back on in the app-server once the
    // holder, hints and host are per-session instead of process-wide.
    let tier_c = !is_app_server;
    let native_holder = NativeHolder::new();
    if tier_c && ext_tools_wanted(args, light) && !in_subagent {
        for warning in native_holder.sync(plugins, &settings) {
            diagnostics.push((DiagnosticKind::Warning, warning));
        }
    }
    native_tools::set_current(native_holder.clone());
    // The child-side tier C state (PL-18 slice 4b): this process's own identity when spawned
    // as a subagent, and its cached helper connections. The plugin source, the Shell hook
    // and the pool host share it; the next session replaces it.
    let child_native = Arc::new(native_child::ChildNativeState::new());
    // The pool's tier C host for this session (spec D5). The root host holds
    // the holder and resolves the current supervisor on every call, so a
    // mid-session plugin reload is picked up; it is installed whenever native
    // tools are wanted, and mints only while a shared helper exists. A
    // subagent child serves from its own connection (asking its own parent
    // first), only when it has an identity and a parent channel to ask
    // through: without a relay its tools' every call would fail. `None`
    // clears a previous session's host. The app-server installs none (tier C
    // is off there).
    let native_host: Option<Arc<dyn hoocode_code_subagents::pool::NativeChildHost>> = if !tier_c {
        None
    } else if in_subagent {
        if native_child::has_shared_helpers(plugins)
            && hoocode_code_subagents::instance::clearance_relay().is_some()
            && child_native.identity().is_some()
        {
            let shared: std::collections::HashSet<String> = plugins
                .native_helpers()
                .into_iter()
                .filter(|entry| entry.helper.spec.shared)
                .map(|entry| entry.plugin)
                .collect();
            Some(Arc::new(native_child::CliNativeHost::child(
                child_native.clone(),
                shared,
            ))
                as Arc<dyn hoocode_code_subagents::pool::NativeChildHost>)
        } else {
            None
        }
    } else if ext_tools_wanted(args, light) {
        Some(Arc::new(native_child::CliNativeHost::root(
            native_holder.clone(),
            child_native.clone(),
        ))
            as Arc<dyn hoocode_code_subagents::pool::NativeChildHost>)
    } else {
        None
    };
    hoocode_code_subagents::instance::set_native_child_host(native_host);
    // Background shell jobs (`enableBackgroundShell`, on by default) in the
    // interactive TUI only, which shows them and asks about them on quit.
    // Print, json, rpc and app-server runs, the light preset and subagents
    // have none: a job would outlive the process with no one to read it.
    let jobs = (interactive && !light && !in_subagent && settings.enable_background_shell())
        .then(|| background_job_registry(&session_manager, &settings));
    // main.ts: the light preset is an allowlist of the four short-schema tools
    // (their order is the active order), which also keeps extension tools off.
    let (base_tools, mut custom, tools) = if light {
        // Still seeds the subagent env; light mode gets no Agent tool.
        subagent_tools(args, &settings, true, &cwd);
        (
            Some(BaseTools::Override(
                hoocode_code_tools::light::light_tool_definitions(cwd.clone()),
            )),
            Vec::new(),
            Some(
                hoocode_code_tools::light::LIGHT_TOOL_NAMES
                    .map(String::from)
                    .to_vec(),
            ),
        )
    } else {
        // The plugin tools (`ext_`) are attached after the session exists, from its plugin
        // source, so they can follow the plugins (see `plugin_live`).
        let custom = custom_tools(
            args,
            &settings,
            &cwd,
            interactive,
            jobs.as_ref(),
            ask_host.clone(),
        );
        // Shell commands get the tier C identity plus the started helpers' sockets (spec D5)
        // through the spawn hook; a session with no helper gets no extra variable, so these
        // match the default tools exactly until a helper exists. In a subagent the hook
        // emits the child's own identity and its known sockets.
        let hook_holder = native_holder.clone();
        let hook_child_native = child_native.clone();
        let hook_jobs = jobs.clone();
        let factory: BaseToolsFactory = Arc::new(move |ctx| {
            hoocode_code_agent_session::services::default_base_tools_with_jobs_and_hook(
                ctx,
                hook_jobs.clone(),
                Some(if in_subagent {
                    native_child::shell_spawn_hook(hook_child_native.clone())
                } else {
                    native_tools::shell_spawn_hook(hook_holder.clone())
                }),
            )
        });
        (Some(BaseTools::Factory(factory)), custom, None)
    };
    // main.ts: explicit tool flags win over the light preset's allowlist.
    let explicit =
        args.tools.is_some() || args.no_tools == Some(true) || args.no_builtin_tools == Some(true);
    let tools = if explicit { args.tools.clone() } else { tools };
    let no_tools = if args.no_tools == Some(true) {
        Some(hoocode_code_agent_session::NoTools::All)
    } else if args.no_builtin_tools == Some(true) {
        Some(hoocode_code_agent_session::NoTools::Builtin)
    } else {
        None
    };
    // main.ts: the main-session subagent instructions when subagents are on.
    let subagents_on = subagents_allowed(
        light,
        args.subagent.unwrap_or_else(|| settings.enable_subagent()),
        hoocode_code_subagents::depth::can_spawn_subagent(
            None,
            &hoocode_code_subagents::depth::ProcessEnv,
        ),
    );
    let settings = Arc::new(Mutex::new(settings));
    let model_registry = Arc::new(registry);
    if image_tool_wanted(args, interactive, is_app_server, light) {
        custom.push(image_tool(
            &cwd,
            model_registry.clone(),
            auth.clone(),
            settings.clone(),
        ));
        // Video follows the same rule: someone is there to approve each create.
        custom.push(video_tool(&cwd, model_registry.clone(), auth.clone()));
    }
    let plugin_settings = settings.clone();
    let plugin_gate = gate.clone();
    let resources = resource_loader(args, light, &cwd, &agent_dir, &settings, plugins);
    if subagents_on {
        resources
            .loader()
            .add_append_system_prompt(hoocode_code_subagents::tools::build_task_main_prompt());
    }
    // AgentSession's constructor: forward the skill paths to subagents.
    let skill_paths = resources.loader().skill_paths();
    hoocode_code_subagents::instance::update_subagent_skill_paths(skill_paths.clone());
    hoocode_code_subagents::warm::update_warm_subagent_skill_paths(skill_paths);
    // hoo-core's mode system: the active mode's prompt block and tool filter.
    let cwd_str = cwd.to_string_lossy().into_owned();
    let modes = Arc::new(hoocode_code_modes::ModesExtension::new(
        hoocode_code_modes::ModeSession {
            cwd: cwd.clone(),
            session_id: session_manager.session_id().to_string(),
            light,
            mode_search_paths: args
                .mode_paths
                .iter()
                .flatten()
                .map(|p| hoocode_code_resources::node_path::resolve_config_path(p, &cwd_str))
                .collect(),
        },
    ));
    let mode_tools = modes.active().enabled_tools.clone();
    // main.ts: `--disallowed-tools` plus the persisted per-tool disables.
    let mut disallowed_tools = args.disallowed_tools.clone();
    let disabled = settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .disabled_tools();
    if !disabled.is_empty() {
        let list = disallowed_tools.get_or_insert_with(Vec::new);
        for tool in disabled {
            if !list.contains(&tool) {
                list.push(tool);
            }
        }
    }
    let resources = Arc::new(resources);
    *LAST_RESOURCES.lock().unwrap_or_else(|e| e.into_inner()) = Some(resources.clone());
    let services = AgentSessionServices {
        cwd,
        agent_dir,
        auth,
        settings,
        model_registry,
        resource_loader: resources,
        diagnostics: Vec::new(),
    };
    let session = create_agent_session(
        &services,
        session_manager,
        CreateAgentSessionOptions {
            model: model_options.model,
            thinking_level: model_options.thinking_level,
            scoped_models: model_options.scoped_models,
            tools,
            no_tools,
            custom_tools: custom,
            base_tools,
            background_jobs: jobs,
            permission_gate: Some(gate),
            disallowed_tools,
            extensions: Some(modes),
            session_start_event,
            auto_name,
            ..Default::default()
        },
    )
    .session;
    let mode_restricted = mode_tools.is_some();
    if let Some(tools) = mode_tools {
        session.set_active_tools_by_name(&tools);
    }
    // Plugin tools and the plugin MCP servers follow the plugins from here on (PL-4). Attached
    // before the MCP hub, which the source's refresh replaces only when one is attached.
    let ext = ext_tools_wanted(args, light);
    let mcp = mcp_wanted(args, light);
    let subagent = args.task_id.is_some()
        || hoocode_code_subagents::depth::current_subagent_depth(
            &hoocode_code_subagents::depth::ProcessEnv,
        ) > 0;
    session.set_subagent(subagent);
    if ext || mcp {
        let source = Arc::new(plugin_live::PluginToolSource {
            cwd: services.cwd.clone(),
            interactive,
            ext,
            mcp,
            auto_activate: !mode_restricted,
            settings: plugin_settings,
            gate: plugin_gate,
            subagent,
            tier_c,
            native: native_holder.clone(),
            child_native: child_native.clone(),
        });
        for notice in session.attach_plugins(source) {
            diagnostics.push((DiagnosticKind::Warning, notice));
        }
    }
    // A `--tools` name that matches no tool allows nothing: say so at spawn (plugins.md, Naming
    // and identity). Checked after the plugin tools attach, so a plugin tool's name matches.
    for name in session.unmatched_tool_names() {
        diagnostics.push((
            DiagnosticKind::Warning,
            format!("tool \"{name}\" in the tool list matches no tool and is ignored"),
        ));
    }
    // A deny that names no tool denies nothing. The subagent pool adds the plugin lifecycle
    // tools to every child's deny list, and a child never registers them, so those names are
    // left out here rather than warning on every spawn.
    for name in session.unmatched_denied_tool_names() {
        if hoocode_code_tools_optin::PLUGIN_TOOL_NAMES.contains(&name.as_str()) {
            continue;
        }
        diagnostics.push((
            DiagnosticKind::Warning,
            format!("tool \"{name}\" in the disallowed-tools list matches no tool and is ignored"),
        ));
    }
    if mcp {
        attach_mcp(
            &session,
            &services.cwd,
            interactive,
            mode_restricted,
            plugins,
        );
    }
    (session, services)
}

/// Whether this process registers the built-in `Image` and `Video` tools. They are then
/// registered even with `enableImage` / `enableVideo` off, so the setting can turn it on live (the session keeps it out of the
/// active set while it is off). Only the interactive TUI, a root rpc process and the app-server:
/// never print, json, the light preset, a subagent child, a warm worker or a detached run.
fn image_tool_wanted(args: &Args, interactive: bool, is_app_server: bool, light: bool) -> bool {
    let in_subagent = args.task_id.is_some()
        || hoocode_code_subagents::depth::current_subagent_depth(
            &hoocode_code_subagents::depth::ProcessEnv,
        ) > 0;
    if light
        || in_subagent
        || env_flag(hoocode_code_permissions::WARM_WORKER_ENV)
        || crate::detached::is_detached_run()
    {
        return false;
    }
    interactive || is_app_server || args.mode == Some(Mode::Rpc)
}

/// The image limits of this process, in the provider health record under a key of their own.
struct ProviderImageHealth;

impl ImageHealth for ProviderImageHealth {
    fn limit(&self, provider: &str) -> Option<ImageLimit> {
        let record =
            provider_health::get_provider_exhaustion(&provider_health::image_health_key(provider))?;
        Some(ImageLimit {
            retry_in: record.remaining(),
            message: record.message,
        })
    }

    fn limited(&self, provider: &str, message: &str) {
        provider_health::mark_provider_exhausted(
            &provider_health::image_health_key(provider),
            message,
        );
    }

    fn worked(&self, provider: &str) {
        provider_health::clear_provider_exhaustion(&provider_health::image_health_key(provider));
    }
}

/// The `Image` tool of this process. Its model is read from the settings on disk for the cwd on
/// every call (`--models` replaces the scope only in memory, so it is not read here), among the
/// models with auth. Its requests go through the session's auth, with `max_retries` as the
/// tool asks.
fn image_tool(
    cwd: &std::path::Path,
    registry: Arc<ModelRegistry>,
    auth: Arc<dyn AuthLookup + Send + Sync>,
    settings: Arc<Mutex<SettingsManager>>,
) -> ToolDefinition {
    let model_cwd = cwd.to_path_buf();
    let resolve_registry = registry.clone();
    let resolve_auth = auth.clone();
    let resolve_model: ResolveImageModel = Arc::new(move || {
        let settings = SettingsManager::create_default(&model_cwd);
        let entries = settings.scoped_models().unwrap_or_default();
        let available: Vec<Model> = resolve_registry
            .get_available_with_media(resolve_auth.as_ref())
            .into_iter()
            .cloned()
            .collect();
        hoocode_code_models::pick_image_model(&entries, &available)
    });
    let shared = hoocode_code_agent_session::services::authorized_stream_fn(
        registry,
        auth,
        settings,
        Arc::new(Box::new(hoocode_ai_registry::stream_simple)),
    );
    let stream: ImageStreamFn =
        Arc::new(move |model: Model, context, options| shared(model, context, options));
    create_image_tool_definition(ImageToolOptions {
        resolve_model,
        stream,
        health: Arc::new(ProviderImageHealth),
        rows: Some(hoocode_code_task_store::task_store()),
    })
}

/// The `Video` tool of this process. As [`image_tool`], its model is read from the settings on
/// disk for the cwd on every call; a resume uses the model its job was made with.
fn video_tool(
    cwd: &std::path::Path,
    registry: Arc<ModelRegistry>,
    auth: Arc<dyn AuthLookup + Send + Sync>,
) -> ToolDefinition {
    let model_cwd = cwd.to_path_buf();
    let resolve_registry = registry.clone();
    let resolve_auth = auth.clone();
    let resolve_model: ResolveVideoModel = Arc::new(move || {
        let settings = SettingsManager::create_default(&model_cwd);
        let entries = settings.scoped_models().unwrap_or_default();
        let available: Vec<Model> = resolve_registry
            .get_available_with_media(resolve_auth.as_ref())
            .into_iter()
            .cloned()
            .collect();
        hoocode_code_models::pick_video_model(&entries, &available)
    });
    let find_registry = registry.clone();
    let find_auth = auth.clone();
    let find_model: FindVideoModel = Arc::new(move |provider, id| {
        find_registry
            .get_available_with_media(find_auth.as_ref())
            .into_iter()
            .find(|m| m.provider == provider && m.id == id && m.is_video_only())
            .cloned()
            .ok_or_else(|| {
                format!(
                    "No login for {provider}, which made this video. Use /login for {provider}."
                )
            })
    });
    create_video_tool_definition(VideoToolOptions {
        resolve_model,
        find_model,
        backend: Arc::new(crate::video_backend::HttpVideoBackend { registry, auth }),
        rows: Some(hoocode_code_task_store::task_store()),
        timing: Timing::default(),
    })
}

/// MCP servers start in this process only when its tool list can use them: no `--tools` list
/// (all tools), or a list with an entry that can select an MCP tool. Light mode and `--no-tools`
/// start none.
fn mcp_wanted(args: &Args, light: bool) -> bool {
    if light || args.no_tools == Some(true) {
        return false;
    }
    args.tools.as_ref().is_none_or(|tools| {
        tools
            .iter()
            .any(|t| selects(t, ToolSelector::may_match_mcp))
    })
}

/// Whether a `--tools` entry parses as a selector that `may` accepts. A malformed entry selects
/// nothing (see `tool_listed`).
fn selects(entry: &str, may: fn(&ToolSelector) -> bool) -> bool {
    ToolSelector::parse(entry).is_ok_and(|selector| may(&selector))
}

/// Plugin WASM components are loaded only when the session's tool list can use their tools: as
/// for MCP, no `--tools` list or a list with an entry that can select a plugin tool. Light mode
/// and `--no-tools` load none. Subagents follow the same rule, from their own `--tools` list.
fn ext_tools_wanted(args: &Args, light: bool) -> bool {
    if light || args.no_tools == Some(true) {
        return false;
    }
    args.tools.as_ref().is_none_or(|tools| {
        tools
            .iter()
            .any(|t| selects(t, ToolSelector::may_match_plugin_wasm))
    })
}

/// Load the session's MCP servers and start the trusted ones in the background. Untrusted
/// servers stay off; print and rpc say so on stderr and never prompt (fail closed). The
/// interactive mode asks about the rest, answers server questions (elicitation) and starts
/// logins. Print and rpc never start a login: a server that needs one is reported on stderr,
/// and its server questions are declined. Print and rpc wait here, once, up to
/// `STARTUP_WAIT` for the trusted servers to finish connecting, so the first prompt has their
/// tools; a server still connecting then is reported on stderr and skipped for that prompt.
/// The session's MCP hub for `cwd` and the plugins' servers, wired for the mode: the TUI answers
/// elicitation; print and rpc decline it and report on stderr. Not started.
pub(crate) fn new_mcp_hub(
    cwd: &std::path::Path,
    interactive: bool,
    plugin_servers: &[hoocode_code_mcp::PluginServers],
) -> std::sync::Arc<hoocode_code_agent_session::mcp::McpHub> {
    let hub = std::sync::Arc::new(
        hoocode_code_agent_session::mcp::McpHub::for_folder_with_plugins(cwd, plugin_servers),
    );
    // The panel's MCP tab reads the hub's rows from the process-wide task store.
    hub.set_task_rows(hoocode_code_task_store::task_store());
    if interactive {
        hub.set_elicitation(std::sync::Arc::new(
            hoocode_code_tui_app::mcp_elicitation::TuiElicitation,
        ));
    } else {
        hub.set_elicitation(std::sync::Arc::new(
            hoocode_code_agent_session::mcp::DeclineElicitation::new(report_mcp_on_stderr),
        ));
        hub.set_notifier(report_mcp_on_stderr);
        for prompt in hub.pending_prompts() {
            eprintln!(
                "hoocode: not starting MCP servers from {} ({}): they are not trusted. Trust them in interactive mode.",
                prompt.source.label(),
                prompt.source.path().display()
            );
        }
    }
    hub
}

fn attach_mcp(
    session: &AgentSession,
    cwd: &std::path::Path,
    interactive: bool,
    mode_restricted: bool,
    plugins: &hoocode_code_plugins::PluginSet,
) {
    // A plugin change that builds a new hub later waits for it the same way, in print and rpc.
    session.set_wait_for_mcp_startup(!interactive);
    let hub = new_mcp_hub(cwd, interactive, &plugins.mcp_servers());
    hub.start();
    if !interactive {
        // Print and rpc answer their first prompt with the servers that connect in time. This
        // runs at the entry point, before any prompt, and never on a runtime worker.
        let slow = hub.wait_for_startup(hoocode_code_agent_session::mcp::STARTUP_WAIT);
        for server in &slow {
            report_mcp_on_stderr(format!(
                "MCP server {} did not finish starting within {} s; its tools are skipped for this run.",
                server.name,
                hoocode_code_agent_session::mcp::STARTUP_WAIT.as_secs()
            ));
        }
        for server in hub.servers() {
            if let hoocode_code_agent_session::mcp::McpStatus::Failed(reason) = &server.status {
                report_mcp_on_stderr(format!("MCP server {} failed: {reason}", server.name));
            }
        }
    }
    session.attach_mcp(hub, !mode_restricted);
}

/// Print and rpc: MCP notices go to stderr, as the untrusted-server notices do.
fn report_mcp_on_stderr(message: String) {
    eprintln!("hoocode: {message}");
}

/// The tokio runtime the CLI drives async work on (agent runs, OAuth): the
/// process's `hoocode-io` runtime. Provider streams spawn onto it
/// (`spawn_producer` uses the current runtime).
pub(crate) fn async_runtime() -> tokio::runtime::Handle {
    hoocode_runtime::io_handle()
}

/// `runPrintMode` (print-mode.ts) plus the `prepareInitialMessage` step of
/// `main.ts`. Returns the process exit code.
pub fn run_print_mode(
    args: &Args,
    mode: PrintMode,
    stdin_content: Option<String>,
    color: bool,
    output: &mut dyn Write,
    err: &mut dyn Write,
) -> std::io::Result<i32> {
    let ran: Arc<Mutex<std::collections::BTreeMap<String, ToolOrigin>>> =
        Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let code = run_print_body(args, mode, stdin_content, color, output, err, &ran);
    // After the run, so the note names only the tools that actually ran.
    // A subagent child asks its parent instead, so the note is not true of it.
    // A detached run parks instead of running ungated calls, so it has no such note.
    let asked =
        relays_clearance(args) && hoocode_code_subagents::instance::clearance_relay().is_some();
    if let (false, ApprovalChannel::Headless { fail_closed: false }) =
        (asked, print_approval_channel(args))
    {
        let names = ran.lock().map(|set| set.clone()).unwrap_or_default();
        if let Some(note) = ungated_run_note(print_mode_label(mode), &names) {
            writeln!(err, "{note}")?;
        }
    }
    code
}

/// The `--print` / `--mode json` label used in the approval note.
fn print_mode_label(mode: PrintMode) -> &'static str {
    match mode {
        PrintMode::Json => "--mode json",
        PrintMode::Text => "--print",
    }
}

/// The one stderr line for a print or json run that asked nobody for approval:
/// it names the tools that ran and would have needed approval in rpc, and says
/// that its subagents, whose such calls this run decides for them, get the
/// same answer. `None` when no such tool ran.
fn ungated_run_note(
    mode_label: &str,
    ran: &std::collections::BTreeMap<String, ToolOrigin>,
) -> Option<String> {
    let names: Vec<&str> = ran
        .iter()
        .filter(|(name, origin)| hoocode_code_permissions::is_approval_tool(name, origin))
        .map(|(name, _)| name.as_str())
        .collect();
    (!names.is_empty()).then(|| {
        format!(
            "Note: {mode_label} does not ask for tool approval; these tools ran without it: {}. \
             Its subagents get the same answer from these rules: their tools that need approval run too.",
            names.join(", ")
        )
    })
}

/// The run itself. `ran` collects the names of the tools that started.
fn run_print_body(
    args: &Args,
    mode: PrintMode,
    stdin_content: Option<String>,
    color: bool,
    output: &mut dyn Write,
    err: &mut dyn Write,
    ran: &Arc<Mutex<std::collections::BTreeMap<String, ToolOrigin>>>,
) -> std::io::Result<i32> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let home = hoocode_home::home_dir();
    install_clearance_relay(args);
    let (session, diagnostics) = build_session(args, false);
    if let Some(gate) = DETACHED_PARK_GATE.get() {
        gate.set_park_handler(crate::detached::park_handler(session.clone()));
    }
    install_headless_clearance_relay(args, session.cwd());
    let ran_tools = Arc::clone(ran);
    let _ran_subscription = session.subscribe(move |event| match event {
        AgentSessionEvent::Agent(AgentEvent::ToolExecutionStart {
            tool_name, origin, ..
        }) => {
            if let Ok(mut set) = ran_tools.lock() {
                set.insert(
                    tool_name.clone(),
                    origin.clone().unwrap_or(ToolOrigin::BuiltIn),
                );
            }
        }
        // The auto-picked model was refused and the session switched: say so
        // on stderr (stdout stays the answer).
        AgentSessionEvent::ModelFallback {
            from,
            to,
            error_message,
        } => {
            let reason = error_message.lines().next().unwrap_or("").trim();
            eprintln!("{from} is not available on this account ({reason}). Switched to {to}.");
        }
        _ => {}
    });
    let mut messages = args.messages.clone();
    let (initial_message, initial_images) = match crate::initial_message::prepare_initial_message(
        &args.file_args,
        &mut messages,
        stdin_content.as_deref(),
        session.settings().image_auto_resize(),
        &cwd,
        home.as_deref(),
    ) {
        Ok(prepared) => prepared,
        Err(message) => {
            writeln!(err, "{}", crate::red(color, &message))?;
            record_early_exit(&session, args, &message);
            return Ok(1);
        }
    };
    report_diagnostics(err, color, &diagnostics)?;
    if diagnostics
        .iter()
        .any(|(kind, _)| *kind == DiagnosticKind::Error)
    {
        record_early_exit(&session, args, "startup diagnostics reported an error");
        return Ok(1);
    }
    if session.model().is_none() {
        let message = hoocode_code_auth::auth_guidance::format_no_models_available_message();
        writeln!(err, "{}", crate::red(color, &message))?;
        record_early_exit(&session, args, &message);
        return Ok(1);
    }

    // A spawned subagent (json mode + `--task-id`): heartbeats, only the
    // events the parent pool consumes, the turn cap, and result.json.
    let task_id = args
        .task_id
        .clone()
        .filter(|id| mode == PrintMode::Json && !id.is_empty());

    // `--mode json`: the session header, then every session event as it
    // happens. Listeners run on runtime threads; lines go through a channel and
    // are written here, between polls of the running prompt.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let heartbeat = task_id.as_ref().map(|_| {
        // An immediate ping, so a child that crashes during startup surfaces
        // its error instead of stalling silently until the first heartbeat.
        let _ = tx.send(json_line(&serde_json::json!({"ping": true})));
        let tx = tx.clone();
        async_runtime().spawn(async move {
            let mut interval = tokio::time::interval(SUBAGENT_HEARTBEAT);
            interval.tick().await;
            loop {
                interval.tick().await;
                if tx
                    .send(json_line(&serde_json::json!({"ping": true})))
                    .is_err()
                {
                    break;
                }
            }
        })
    });
    let is_subagent = task_id.is_some();
    // One writer per result.json: the normal path and the SIGTERM path race
    // for it, and whichever gets there first is the one that counts.
    let result_written = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _sub = (mode == PrintMode::Json).then(|| {
        let header =
            hoocode_code_session::FileEntry::Session(session.session_manager().header().clone());
        let _ = tx.send(json_line(
            &serde_json::to_value(&header).unwrap_or_default(),
        ));
        let tx = tx.clone();
        // A subagent's text deltas are coalesced at the source (T3.1): the parent
        // only consumes the event types `child_stdout_events` lets through.
        let deltas = std::sync::Mutex::new(hoocode_code_subagents::live::DeltaCoalescer::default());
        session.subscribe(move |event| {
            let value = event.to_json();
            if !is_subagent {
                let _ = tx.send(json_line(&value));
                return;
            }
            let mut deltas = deltas.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            for out in hoocode_code_subagents::live::child_stdout_events(value, &mut deltas, now) {
                let _ = tx.send(json_line(&out));
            }
        })
    });
    drop(tx);
    // SA-12: a root detached run enforces its own limits (no parent reaps it). It is not
    // a subagent child, which may inherit `HOOCODE_DETACHED`.
    let detached_limits = task_id.is_none() && crate::detached::is_detached_run();
    let reached_max_turns = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Set when the turn cap actually stops the run (its abort is applied), not merely reached.
    let stopped_at_cap = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _turn_limit = args
        .max_turns
        .filter(|cap| (is_subagent || detached_limits) && *cap > 0)
        .map(|cap| {
            turn_limit(
                &session,
                cap,
                reached_max_turns.clone(),
                stopped_at_cap.clone(),
            )
        });
    let reached_deadline = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _deadline = args
        .deadline_ms
        .filter(|ms| (is_subagent || detached_limits) && *ms > 0)
        .map(|ms| {
            deadline_wrap_up(
                &session,
                ms,
                wrap_up_after(ms, is_subagent),
                reached_deadline.clone(),
            )
        });
    // A spawned subagent's own guard: its token limit and repeated calls.
    let guard_flags = Arc::new(RunGuardFlags::default());
    let _run_guard =
        is_subagent.then(|| run_guard(&session, args.token_limit, guard_flags.clone()));
    // Set when the deadline stops a detached run mid-run.
    let deadline_stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _deadline_stop = args
        .deadline_ms
        .filter(|ms| detached_limits && *ms > 0)
        .map(|ms| deadline_stop(&session, ms, deadline_stopped.clone()));
    // The limit that stopped a detached run, with its exit reason; `None` otherwise.
    let detached_limit = || -> Option<String> {
        if !detached_limits {
            return None;
        }
        let turn_cap = args
            .max_turns
            .filter(|_| stopped_at_cap.load(std::sync::atomic::Ordering::SeqCst));
        let deadline = args
            .deadline_ms
            .filter(|_| deadline_stopped.load(std::sync::atomic::Ordering::SeqCst));
        crate::detached::limit_stop_reason(turn_cap, deadline)
    };
    // The lifeguard signals before it kills: SIGUSR1 for a stall, SIGTERM at the
    // deadline. Both paths write the result file through `result_written`, so
    // exactly one of them wins.
    let _terminator = task_id.as_ref().map(|id| {
        termination_handler(
            session.clone(),
            id.clone(),
            result_written.clone(),
            guard_flags.clone(),
        )
    });

    // `session.prompt(initialMessage)` then each remaining message in turn. SA-12 row 4b:
    // a detached run with no message, whose session ends in tool results (the user
    // answered its parked call), continues from them instead.
    let continue_run = crate::detached::is_detached_run()
        && task_id.is_none()
        && initial_message.is_none()
        && messages.is_empty()
        && matches!(session.messages().last(), Some(AgentMessage::ToolResult(_)));
    let steps: Vec<Option<&String>> = if continue_run {
        vec![None]
    } else {
        initial_message
            .iter()
            .chain(messages.iter())
            .map(Some)
            .collect()
    };
    let mut initial_images = Some(initial_images);
    for step in steps {
        // The @file images go with the initial message only.
        let images = if initial_message.is_some() {
            initial_images.take().unwrap_or_default()
        } else {
            Vec::new()
        };
        let result = match step {
            Some(prompt) => await_run_writing(
                session.prompt(
                    prompt,
                    PromptOptions {
                        images,
                        ..Default::default()
                    },
                ),
                &mut rx,
                output,
            )?,
            None => await_run_writing(session.continue_run(), &mut rx, output)?,
        };
        write_lines(&mut rx, output)?;
        if let Err(e) = result {
            writeln!(err, "{e}")?;
            if task_id.is_none() {
                let message = e.to_string();
                let limit = detached_limit();
                record_detached_exit(&session, Some(limit.as_deref().unwrap_or(&message)));
            }
            session.dispose();
            shutdown_native_blocking();
            return Ok(1);
        }
    }

    // RT-39: one bounded naming pass; dispose below flushes what it wrote. A run with no
    // session file (`--no-session`) has nowhere to keep a name, so it makes no call.
    // The timer must be made inside the runtime, so build it in the block.
    if session.session_manager().is_persisted() {
        async_runtime().block_on(async {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(5), session.auto_name_now())
                    .await;
        });
    }
    // A spawned subagent writes the audit file the parent pool verifies.
    let mut exit_code = 0;
    if let Some(task_id) = &task_id {
        let stats = session.get_session_stats();
        let mut result = hoocode_code_subagents::result::build_subagent_result(
            &session.messages(),
            Some(hoocode_code_subagents::result::SubagentUsage {
                input: stats.tokens.input as f64,
                output: stats.tokens.output as f64,
                cache_read: stats.tokens.cache_read as f64,
                cache_write: stats.tokens.cache_write as f64,
                cost: stats.cost,
            }),
            hoocode_code_subagents::result::BuildSubagentResultOptions {
                reached_max_turns: reached_max_turns.load(std::sync::atomic::Ordering::SeqCst),
                reached_deadline: reached_deadline.load(std::sync::atomic::Ordering::SeqCst),
                stalled: false,
                reached_token_limit: guard_flags
                    .token_limit
                    .load(std::sync::atomic::Ordering::SeqCst),
                looping: guard_flags
                    .looping
                    .load(std::sync::atomic::Ordering::SeqCst),
            },
        );
        // This subagent's own task subtree, for the parent to render below
        // the dispatching task.
        let tree = hoocode_code_subagents::result::build_task_forest(
            &hoocode_code_task_store::task_store().list(),
        );
        if !tree.is_empty() {
            result.task_tree = Some(tree);
        }
        if result_written.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // A SIGTERM arrived while this run was finishing; its partial result
            // is already on disk and is the same run seen from the end.
            exit_code = 0;
        } else {
            let cwd = std::path::PathBuf::from(session.session_manager().cwd());
            if !hoocode_code_subagents::result::write_subagent_result(&cwd, task_id, &result) {
                // The result file is the whole contract with the parent.
                // Losing it is a failure, not a silent success.
                writeln!(err, "could not write result.json for task {task_id}")?;
                exit_code = 1;
            }
        }
        if result.status == hoocode_code_subagents::result::ResultStatus::Failed {
            exit_code = 1;
        }
    }
    let limit = detached_limit();
    if task_id.is_none() {
        record_detached_exit(&session, limit.as_deref());
    }
    if let Some(heartbeat) = heartbeat {
        heartbeat.abort();
    }
    if let Some(deadline) = _deadline {
        deadline.abort();
    }
    if let Some(deadline) = _deadline_stop {
        deadline.abort();
    }
    drop(_turn_limit);
    drop(_run_guard);
    session.dispose();
    // Root session end: the helpers get `hoocode/sessionEnding` before process exit.
    shutdown_native_blocking();
    drop(_sub);
    write_lines(&mut rx, output)?;

    match mode {
        PrintMode::Text => {
            let result = text_result(&session.messages());
            output.write_all(result.stdout.as_bytes())?;
            output.flush()?;
            if let Some(message) = result.stderr {
                writeln!(err, "{message}")?;
            }
            // A detached run stopped by its own limit failed, whatever its last message said.
            Ok(if limit.is_some() { 1 } else { result.exit_code })
        }
        // json mode never inspects the final message.
        PrintMode::Json => Ok(if limit.is_some() { 1 } else { exit_code }),
    }
}

/// Drives one run to its end on the async runtime, writing the lines its listeners queue
/// (json events) to `output` as they come.
fn await_run_writing(
    run: impl std::future::Future<Output = Result<(), hoocode_code_agent_session::AgentSessionError>>,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    output: &mut dyn Write,
) -> std::io::Result<Result<(), hoocode_code_agent_session::AgentSessionError>> {
    async_runtime().block_on(async {
        tokio::pin!(run);
        loop {
            tokio::select! {
                result = &mut run => break Ok(result),
                Some(line) = rx.recv() => {
                    if let Err(e) = output.write_all(line.as_bytes()).and_then(|_| output.flush()) {
                        break Err(e);
                    }
                }
            }
        }
    })
}

/// SA-12: a detached run ends its file with a `detached_exit` record (done or failed), so
/// its status can be read after the process is gone. A no-op outside a detached run. The
/// caller skips a subagent child, which may inherit the variable.
fn record_detached_exit(session: &AgentSession, run_error: Option<&str>) {
    if !crate::detached::is_detached_run() {
        return;
    }
    let data = crate::detached::detached_exit_data(run_error, &session.messages());
    let mut manager = session.session_manager();
    manager.append_custom_entry(
        hoocode_code_session::detached::DETACHED_EXIT_ENTRY,
        Some(data),
    );
    let _ = manager.flush(hoocode_code_session::SESSION_FLUSH_DEADLINE);
}

/// [`record_detached_exit`] for a run that stops before its first prompt. A subagent
/// child is skipped, as in [`record_detached_exit`]'s callers.
fn record_early_exit(session: &AgentSession, args: &Args, reason: &str) {
    if args.task_id.is_none() {
        record_detached_exit(session, Some(reason));
    }
}

/// main.ts's `createAgentSessionRuntime`: the startup session, and the
/// factory that rebuilds the cwd-bound services when it is replaced.
fn build_session_runtime(
    args: &Args,
    auth: Arc<AuthStorage>,
    interactive: bool,
) -> (AgentSessionRuntime, Diagnostics) {
    let session_manager = initial_session_manager(args, interactive);
    let cwd = std::path::PathBuf::from(session_manager.cwd());
    // RT-39: the TUI names its sessions; the rpc server (not interactive) never does.
    let auto_name = if interactive {
        AutoNameMode::Interactive
    } else {
        AutoNameMode::Off
    };
    let (session, services, diagnostics) = create_runtime(
        args,
        &auth,
        cwd,
        hoocode_code_paths::agent_dir(),
        session_manager,
        None,
        interactive,
        None,
        false,
        auto_name,
    );
    let factory_args = args.clone();
    let factory: hoocode_code_agent_session::RuntimeFactory = Arc::new(move |request| {
        // In-process session replacement (`/new`, `/resume`, `/fork`, rpc `new_session`,
        // ...): the old session was already torn down, so its supervisor ends gracefully in
        // the background — `hoocode/sessionEnding` to every running helper, then kill —
        // instead of relying on `Drop`. Without helpers this does nothing.
        if let Some(old) = native_tools::take_current() {
            hoocode_runtime::io_handle().spawn(async move {
                let _ = old.shutdown().await;
            });
        }
        let (session, services, diagnostics) = create_runtime(
            &factory_args,
            &auth,
            request.cwd,
            request.agent_dir,
            request.session_manager,
            request.session_start_event,
            interactive,
            None,
            false,
            auto_name,
        );
        let created = CreatedRuntime {
            session,
            services,
            diagnostics: runtime_diagnostics(diagnostics),
            model_fallback_message: None,
        };
        Box::pin(async move { Ok(created) })
    });
    let runtime = AgentSessionRuntime::new(
        CreatedRuntime {
            session,
            services,
            diagnostics: runtime_diagnostics(diagnostics.clone()),
            model_fallback_message: None,
        },
        factory,
    );
    (runtime, diagnostics)
}

/// `--mode rpc`: JSON commands on stdin, responses and session events on
/// stdout, until stdin ends. The session lives in an `AgentSessionRuntime`, so
/// new_session/switch_session/fork/clone replace it through the factory.
pub fn run_rpc_mode(args: &Args, color: bool, err: &mut dyn Write) -> std::io::Result<i32> {
    // Children we spawn (json subagents, print runs) fail closed too. A warm
    // worker keeps its own gate open (it is driven over stdio with no client to
    // answer), but it must not hand that opt-out to its children.
    if !env_flag(hoocode_code_permissions::WARM_WORKER_ENV) {
        std::env::set_var(hoocode_code_permissions::FAIL_CLOSED_ENV, "1");
    }
    let (runtime, diagnostics) = build_session_runtime(args, load_auth(), false);
    report_diagnostics(err, color, &diagnostics)?;
    if diagnostics
        .iter()
        .any(|(kind, _)| *kind == DiagnosticKind::Error)
    {
        return Ok(1);
    }
    let stdout = Arc::new(Mutex::new(std::io::stdout()));
    let output: hoocode_code_rpc::RpcOutput = Arc::new(move |value| {
        let line = hoocode_code_rpc::serialize_json_line(value);
        let mut stdout = stdout.lock().unwrap_or_else(|e| e.into_inner());
        let _ = stdout.write_all(line.as_bytes());
        let _ = stdout.flush();
    });
    let host = Arc::new(hoocode_code_rpc::RuntimeHost::new(runtime));
    let code = async_runtime().block_on(hoocode_code_rpc::run_rpc_mode(
        host,
        tokio::io::stdin(),
        output,
    ));
    // Root session end: the helpers get `hoocode/sessionEnding` before process exit.
    shutdown_native_blocking();
    Ok(code)
}

/// `hoocode app-server`: builds sessions for the server the same way the
/// other modes do (settings, models, tools, modes), with the server's gate.
pub(crate) struct AppServerSessions {
    pub args: Args,
    pub cwd: std::path::PathBuf,
    pub session_dir: Option<std::path::PathBuf>,
    pub auth: Arc<AuthStorage>,
}

impl AppServerSessions {
    fn build(
        &self,
        manager: SessionManager,
        model: Option<&str>,
        hooks: hoocode_app_server::SessionHooks,
    ) -> Result<AgentSession, String> {
        let mut args = self.args.clone();
        // Clients send their own default model (e.g. the Codex TUI's). Only
        // a model hoocode has auth for, named exactly, overrides ours.
        if let Some(model) = model.and_then(|m| self.available_model(m)) {
            args.model = Some(model);
            args.provider = None;
        }
        let (session, _, diagnostics) = create_runtime(
            &args,
            &self.auth,
            self.cwd.clone(),
            hoocode_code_paths::agent_dir(),
            manager,
            None,
            false,
            Some(hooks),
            true,
            AutoNameMode::Interactive,
        );
        if let Some((_, message)) = diagnostics
            .iter()
            .find(|(kind, _)| *kind == DiagnosticKind::Error)
        {
            session.dispose();
            return Err(message.clone());
        }
        Ok(session)
    }

    pub fn create(
        &self,
        model: Option<&str>,
        hooks: hoocode_app_server::SessionHooks,
    ) -> Result<AgentSession, String> {
        let manager = SessionManager::create(self.cwd.to_string_lossy(), self.session_dir.clone());
        self.build(manager, model, hooks)
    }

    pub fn open(
        &self,
        path: &std::path::Path,
        model: Option<&str>,
        hooks: hoocode_app_server::SessionHooks,
    ) -> Result<AgentSession, String> {
        let manager = SessionManager::open(path, self.session_dir.clone(), None);
        // Another process holds the file: refuse rather than hand out a read-only session.
        if let Some(pid) = manager.lock_held_by() {
            return Err(hoocode_code_session::session_in_use_message(pid, path));
        }
        self.build(manager, model, hooks)
    }

    /// The directory sessions for this workspace are saved in.
    pub fn sessions_dir(&self) -> std::path::PathBuf {
        self.session_dir.clone().unwrap_or_else(|| {
            hoocode_code_session::manager::default_session_dir(&self.cwd.to_string_lossy())
        })
    }

    /// `provider/id` of the available model `wanted` names exactly (as
    /// `provider/id`, or a bare id; for a bare id the default provider wins).
    fn available_model(&self, wanted: &str) -> Option<String> {
        let registry = load_registry(&self.auth);
        let available = registry.get_available(self.auth.as_ref());
        let full = |m: &&Model| format!("{}/{}", m.provider, m.id);
        if let Some(m) = available.iter().find(|m| full(m) == wanted) {
            return Some(full(m));
        }
        let default_provider = SettingsManager::create_default(&self.cwd).default_provider();
        let mut matches: Vec<&&Model> = available.iter().filter(|m| m.id == wanted).collect();
        matches.sort_by_key(|m| Some(&m.provider) != default_provider.as_ref());
        matches.first().map(|m| full(m))
    }

    /// The available model `name` names exactly.
    pub fn resolve_model(&self, name: &str) -> Option<Model> {
        let full = self.available_model(name)?;
        let (provider, id) = full.split_once('/')?;
        load_registry(&self.auth).find(provider, id).cloned()
    }

    /// The run's model scope (`--models`, else `scopedModels`) and whether one
    /// is set. Scoped entries are resolved against the models with auth.
    fn scope(&self) -> (SettingsManager, bool, Vec<ResolvedScoped>) {
        let registry = load_registry(&self.auth);
        let mut settings = SettingsManager::create_default(&self.cwd);
        if let Some(patterns) = &self.args.models {
            apply_models_flag(&mut settings, patterns);
        }
        let entries = settings.scoped_models().unwrap_or_default();
        let available: Vec<Model> = registry
            .get_available(self.auth.as_ref())
            .into_iter()
            .cloned()
            .collect();
        let scoped = resolve_scoped_models(&entries, &available);
        let has_scope = entries.iter().any(is_chat_entry);
        (settings, has_scope, scoped)
    }

    /// The scope entry `name` (an alias, `id`, `provider/id`, or a part of the
    /// id) matches. `Ok(None)` without a scope. A name outside it is `Err`.
    pub fn scoped(&self, name: &str) -> Result<Option<ScopedInfo>, String> {
        let (_, has_scope, scoped) = self.scope();
        if !has_scope {
            return Ok(None);
        }
        match match_scoped_model(name, &scoped) {
            // The entry's own effort only: a switch with none keeps the
            // thread's current level (settings' default is for new threads).
            Ok(found) => Ok(Some(ScopedInfo {
                model: format!("{}/{}", found.model.provider, found.model.id),
                effort: found
                    .effort
                    .clone()
                    .map(|level| clamp_effort(level, &found.model)),
                alias: found.alias.clone(),
                category: found.category.map(|c| c.as_str().to_string()),
            })),
            // An ambiguous name is in the scope, just not uniquely: say so.
            Err(message) if !message.starts_with("no scoped model matches") => Err(message),
            Err(_) => {
                let list = scoped
                    .iter()
                    .map(|s| {
                        s.alias
                            .clone()
                            .unwrap_or_else(|| format!("{}/{}", s.model.provider, s.model.id))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(format!(
                    "model {name} is not in your scoped models ({list})"
                ))
            }
        }
    }

    /// Models with auth configured, for `model/list`. With a model scope
    /// (`--models` or `scopedModels`), the scoped models come first in scope
    /// order and the rest are hidden; without one, none are. A model listed
    /// twice in the scope keeps its first entry.
    pub fn models(&self) -> Vec<ModelEntry> {
        let registry = load_registry(&self.auth);
        let (settings, has_scope, scoped) = self.scope();
        let default = settings.default_model();
        let default_effort = settings.default_thinking_level().map(ThinkingLevel::from);
        let is_default = |m: &Model| default.as_deref() == Some(m.id.as_str());
        let mut listed: Vec<ModelEntry> = Vec::new();
        for sm in &scoped {
            if listed.iter().any(|e| same_model(&e.model, &sm.model)) {
                continue;
            }
            listed.push(ModelEntry {
                model: sm.model.clone(),
                is_default: is_default(&sm.model),
                hidden: false,
                category: sm.category.map(|c| c.as_str().to_string()),
                alias: sm.alias.clone(),
                effort: sm.effort.clone().or_else(|| default_effort.clone()),
            });
        }
        for m in registry.get_available(self.auth.as_ref()) {
            if listed.iter().any(|e| same_model(&e.model, m)) {
                continue;
            }
            listed.push(ModelEntry {
                model: m.clone(),
                is_default: is_default(m),
                hidden: has_scope,
                category: None,
                alias: None,
                effort: default_effort.clone(),
            });
        }
        listed
    }
}

/// The same model (`provider` and `id`).
fn same_model(a: &Model, b: &Model) -> bool {
    a.provider == b.provider && a.id == b.id
}

/// Auth for the app-server's sessions.
pub(crate) fn app_server_auth() -> Arc<AuthStorage> {
    load_auth()
}

/// The CLI's diagnostics as `AgentSessionRuntimeDiagnostic`s.
fn runtime_diagnostics(diagnostics: Diagnostics) -> Vec<AgentSessionRuntimeDiagnostic> {
    diagnostics
        .into_iter()
        .map(|(kind, message)| AgentSessionRuntimeDiagnostic {
            kind: match kind {
                DiagnosticKind::Error => hoocode_code_agent_session::DiagnosticKind::Error,
                DiagnosticKind::Warning => hoocode_code_agent_session::DiagnosticKind::Warning,
            },
            message,
        })
        .collect()
}

/// Heartbeat cadence for spawned subagents (the parent's lifeguard stalls
/// after 60s of silence).
const SUBAGENT_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long before its wall-clock deadline a spawned subagent is asked to stop
/// investigating and write its result.
///
/// Without this lead the run is simply killed at the deadline and every turn of
/// work it finished is thrown away: `result.json` is only written after
/// `prompt()` returns, so a `SIGKILL` loses the lot. Ninety seconds covers the
/// one or two turns a model needs to turn its findings into a summary — the
/// recorded subagent runs took 5-65s a turn.
const DEADLINE_WRAP_UP_LEAD: std::time::Duration = std::time::Duration::from_secs(90);

/// Stop a spawned child at the lifeguard's signal and write its partial result.
///
/// The lifeguard stops a spawned child in one of two ways, and the child must
/// tell them apart so a stall is never reported as a run that ran out of time:
///
/// - `SIGTERM`: the hard deadline passed (`reached_deadline`).
/// - `SIGUSR1`: no progress or over the memory limit (`stalled`). Not a
///   deadline: the run did not use up its time.
///
/// Either way the child writes the partial result from whatever the session
/// already holds and exits. A child parked inside a provider call will not read
/// a steer, so this does not ask. `build_subagent_result` gives that a real
/// summary and confidence 0.6, which clears the verifier's 0.5 floor, and the
/// pool already accepts a valid result from a reaped task.
///
/// The signal handlers are installed synchronously, before this returns, so a
/// lifeguard signal can never reach the default action (which would kill the
/// child without a result).
///
/// Returns `None` when the handlers cannot be installed, and always off unix.
#[cfg(unix)]
fn termination_handler(
    session: AgentSession,
    task_id: String,
    result_written: Arc<std::sync::atomic::AtomicBool>,
    guard: Arc<RunGuardFlags>,
) -> Option<tokio::task::JoinHandle<()>> {
    use tokio::signal::unix::{signal, SignalKind};
    // Registered here, inside the runtime context, so the handlers exist
    // before the child does any work.
    let runtime = async_runtime();
    let _enter = runtime.enter();
    let mut terminate = signal(SignalKind::terminate()).ok()?;
    let mut stall = signal(SignalKind::user_defined1()).ok()?;
    let handle = runtime.spawn(async move {
        let stalled = tokio::select! {
            _ = terminate.recv() => false,
            _ = stall.recv() => true,
        };
        if result_written.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        // SIGTERM is the deadline stop; SIGUSR1 is a stall. Only the deadline
        // claims the run ran out of time.
        let stats = session.get_session_stats();
        let result = hoocode_code_subagents::result::build_subagent_result(
            &session.messages(),
            Some(hoocode_code_subagents::result::SubagentUsage {
                input: stats.tokens.input as f64,
                output: stats.tokens.output as f64,
                cache_read: stats.tokens.cache_read as f64,
                cache_write: stats.tokens.cache_write as f64,
                cost: stats.cost,
            }),
            hoocode_code_subagents::result::BuildSubagentResultOptions {
                reached_max_turns: false,
                reached_deadline: !stalled,
                stalled,
                reached_token_limit: guard.token_limit.load(std::sync::atomic::Ordering::SeqCst),
                looping: guard.looping.load(std::sync::atomic::Ordering::SeqCst),
            },
        );
        let cwd = std::path::PathBuf::from(session.session_manager().cwd());
        hoocode_code_subagents::result::write_subagent_result(&cwd, &task_id, &result);
        // The session log answers the calls this stop cut short.
        let _ = session.try_close_unanswered_tool_calls();
        let _ = hoocode_code_session::flush_session_writes(
            hoocode_code_session::SESSION_FLUSH_DEADLINE,
        );
        // The pool is watching for this exit; it already knows why.
        std::process::exit(0);
    });
    Some(handle)
}

#[cfg(not(unix))]
fn termination_handler(
    _session: AgentSession,
    _task_id: String,
    _result_written: Arc<std::sync::atomic::AtomicBool>,
    _guard: Arc<RunGuardFlags>,
) -> Option<tokio::task::JoinHandle<()>> {
    None
}

/// Share of a subagent's time limit after which it is asked to wrap up.
const SUBAGENT_WRAP_UP_AT: f64 = 0.8;

/// When to ask a run to wrap up, measured from its start.
///
/// A spawned subagent is asked at 80% of its time limit, or
/// [`DEADLINE_WRAP_UP_LEAD`] before it, whichever comes first. The fixed
/// 90-second lead alone was too late for a run inside a long tool call (the
/// Shell tool may run 20 minutes): the steer only lands at the next turn, by
/// when the lifeguard has killed the run. 80% of the 60-minute default leaves
/// 12 minutes. A detached root run keeps the fixed lead.
fn wrap_up_after(deadline_ms: u64, is_subagent: bool) -> std::time::Duration {
    let deadline = std::time::Duration::from_millis(deadline_ms);
    let lead = deadline.saturating_sub(DEADLINE_WRAP_UP_LEAD);
    if !is_subagent {
        return lead;
    }
    lead.min(deadline.mul_f64(SUBAGENT_WRAP_UP_AT))
}

/// What a subagent's [`run_guard`] decided, read when its result is written.
#[derive(Default)]
struct RunGuardFlags {
    /// The token-limit wrap-up landed, or the limit stopped the run.
    token_limit: std::sync::atomic::AtomicBool,
    /// The repeat check asked the run to wrap up, or stopped it.
    looping: std::sync::atomic::AtomicBool,
}

/// Tool calls the repeat check looks back over.
const REPEAT_WINDOW: usize = 10;
/// The same call with the same result this many times in the window is a
/// repeat.
const REPEAT_THRESHOLD: usize = 3;
/// Tools whose identical answers are expected: polling a run or a job that is
/// still going.
const POLLING_TOOLS: &[&str] = &[
    "AgentOutput",
    "TaskOutput",
    "ShellOutput",
    "BashOutput",
    "Sleep",
];

/// The repeat check: a window of recent `(call, result)` fingerprints.
///
/// A call only repeats when its tool, its arguments *and* its result match: an
/// edit-and-retest cycle runs the same command many times, but its output
/// changes, so it never counts. Each fingerprint is a 64-bit hash, so the
/// window costs 80 bytes and one hash of each result's text.
#[derive(Default)]
struct RepeatCheck {
    window: std::collections::VecDeque<u64>,
    /// Repeats found so far: 1 nudges, 2 asks for the summary, 3 stops.
    strikes: u8,
}

impl RepeatCheck {
    /// Record one finished call. `Some(tool)` when it completes a repeat; the
    /// window is then cleared, so the next strike needs fresh repeats.
    fn record(&mut self, name: &str, args: &serde_json::Value, result: &[Content]) -> bool {
        use std::hash::{Hash, Hasher};
        if POLLING_TOOLS.contains(&name) {
            return false;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        name.hash(&mut hasher);
        args.to_string().hash(&mut hasher);
        for block in result {
            if let Content::Text(text) = block {
                text.text.hash(&mut hasher);
            }
        }
        let print = hasher.finish();
        if self.window.len() == REPEAT_WINDOW {
            self.window.pop_front();
        }
        self.window.push_back(print);
        let seen = self.window.iter().filter(|p| **p == print).count();
        if seen < REPEAT_THRESHOLD {
            return false;
        }
        self.window.clear();
        self.strikes = self.strikes.saturating_add(1);
        true
    }
}

/// What a subagent's guards ask of its run. Applied at the next `turn_start`,
/// for the reason [`turn_limit`] gives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GuardAction {
    Steer(String),
    Abort,
}

/// Turns after the crossing turn at whose `turn_end` the run is aborted, if it
/// has not ended. See [`TokenGuard`].
const TOKEN_GRACE_TURNS: u32 = 2;

/// A spawned subagent's token limit, decided at each `turn_end` from the tokens
/// that turn generated (output plus cache writes). It holds no session state, so
/// its turn sequence is tested on its own (`run_guard_tests`).
///
/// - **80%**: the run is steered to wrap up, once. A turn that jumps past 80%
///   and 100% together gets only the limit steer.
/// - **100%** (the crossing turn T): the run is steered to answer with its
///   summary and no tool calls, once. Tools stay enabled: removing them would
///   change the prompt and lose the provider's prompt cache.
/// - **Grace**: the run is not stopped at the crossing. Turn T+1 and T+2 may
///   finish. The abort is decided at `turn_end` of T+2 (never later) and applied
///   at the start of T+3. Why T+2 is the first turn that can answer the steer:
///   a steer decided at T's `turn_end` is queued at T+1's `turn_start`
///   ([`turn_limit`] has the reason). The agent loop takes queued steers after a
///   turn's `turn_end` (`pending = collect_pending_messages(..)` in
///   `crates/hoocode-agent-loop/src/lib.rs`, after `TurnEnd`) and sends them at
///   the top of the next request. So the steer is first in T+2's request.
/// - If the run ends naturally in grace, nothing is aborted. If it ends at T
///   itself, no steer was ever queued, and the run ends on its last text.
///   Either way `reached` is set and the result is Partial.
///
/// `reached` is set by the first steer; the abort always comes after one.
#[derive(Default)]
struct TokenGuard {
    limit: Option<u64>,
    generated: u64,
    /// The 80% steer has been decided.
    warned: bool,
    /// Turns that ended since the crossing turn; `None` before it.
    grace_turns: Option<u32>,
    reached: bool,
}

impl TokenGuard {
    fn new(limit: Option<u64>) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// True on a turn the token limit speaks: it emits a steer, or the run is
    /// in grace. [`run_guard`] keeps its repeat check quiet then, so the model
    /// gets one clear instruction.
    fn speaks(&self, actions: &[GuardAction]) -> bool {
        self.grace_turns.is_some() || actions.iter().any(|a| matches!(a, GuardAction::Steer(_)))
    }

    /// Count one turn's generated tokens and say what the run is told now.
    fn on_turn_end(&mut self, tokens: u64) -> Vec<GuardAction> {
        let Some(limit) = self.limit else {
            return Vec::new();
        };
        if let Some(turns) = self.grace_turns {
            let turns = turns.saturating_add(1);
            self.grace_turns = Some(turns);
            return if turns == TOKEN_GRACE_TURNS {
                vec![GuardAction::Abort]
            } else {
                Vec::new()
            };
        }
        self.generated = self.generated.saturating_add(tokens);
        if self.generated >= limit {
            self.grace_turns = Some(0);
            self.reached = true;
            return vec![GuardAction::Steer(format!(
                "You have reached your {limit}-token limit for this task. Do not call any more tools. Reply now with your final summary of findings, results and anything left undone."
            ))];
        }
        let wrap_up_at = (limit as f64 * 0.8).floor() as u64;
        if self.generated >= wrap_up_at && !self.warned {
            self.warned = true;
            self.reached = true;
            let used = self.generated;
            return vec![GuardAction::Steer(format!(
                "You have used {used} of your {limit}-token limit for this task. Stop investigating or making changes now and write your final summary of findings and results in your next message."
            ))];
        }
        Vec::new()
    }
}

/// A spawned subagent's own guard on two limits the turn cap and the
/// deadline do not see:
///
/// - **Token limit** (`--token-limit`): the tokens the run generated (output
///   plus cache writes, the parent's budget count; context re-sent each turn
///   is not counted, which would grow with the square of the turns). At 80%
///   the run is asked to wrap up; at 100% it is asked for its summary with no
///   tool calls, and stopped two turns after the turn that crossed it. See
///   [`TokenGuard`] for the turn sequence.
/// - **Repeats**: the same tool call with the same result three times in the
///   last ten calls. The first time the run is told and keeps going; the
///   second time it is asked for its summary; the third time it is stopped.
///   On a turn where the token limit speaks (a steer, or grace) the repeat
///   check does not run, so the model gets one instruction.
///
/// It reads only what each `turn_end` carries (the turn's usage, its calls
/// and their results), never the session, so it takes no session lock.
/// Steers and aborts are applied at the next `turn_start`, for the reason
/// [`turn_limit`] gives.
fn run_guard(
    session: &AgentSession,
    token_limit: Option<u64>,
    flags: Arc<RunGuardFlags>,
) -> hoocode_code_agent_session::SessionSubscription {
    use hoocode_agent_types::AgentEvent;
    use hoocode_code_agent_session::AgentSessionEvent;
    use std::sync::atomic::Ordering;

    #[derive(Default)]
    struct State {
        tokens: TokenGuard,
        repeats: RepeatCheck,
        stopping: bool,
        deferred: Vec<GuardAction>,
    }
    let state = Mutex::new(State {
        tokens: TokenGuard::new(token_limit),
        ..State::default()
    });
    let target = session.clone();
    session.subscribe(move |event| {
        let AgentSessionEvent::Agent(event) = event else {
            return;
        };
        match event {
            AgentEvent::TurnStart => {
                // Take the actions and let go of the lock before acting: a steer
                // or an abort may emit events back into this listener.
                let actions = std::mem::take(
                    &mut state.lock().unwrap_or_else(|e| e.into_inner()).deferred,
                );
                for action in actions {
                    match action {
                        GuardAction::Steer(text) => {
                            let _ = target.steer(&text, &[]);
                        }
                        GuardAction::Abort => {
                            let session = target.clone();
                            async_runtime().spawn(async move { session.abort().await });
                        }
                    }
                }
            }
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => {
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                if state.stopping {
                    return;
                }
                let tokens = message
                    .usage
                    .output
                    .saturating_add(message.usage.cache_write);
                let actions = state.tokens.on_turn_end(tokens);
                if state.tokens.reached {
                    flags.token_limit.store(true, Ordering::SeqCst);
                }
                let token_speaks = state.tokens.speaks(&actions);
                if actions.contains(&GuardAction::Abort) {
                    state.stopping = true;
                }
                state.deferred.extend(actions);
                if state.stopping || token_speaks {
                    return;
                }
                for result in tool_results.iter() {
                    let args = message.content.iter().find_map(|c| match c {
                        Content::ToolCall(call) if call.id == result.tool_call_id => {
                            Some(&call.arguments)
                        }
                        _ => None,
                    });
                    let Some(args) = args else { continue };
                    if !state.repeats.record(&result.tool_name, args, &result.content) {
                        continue;
                    }
                    let tool = &result.tool_name;
                    match state.repeats.strikes {
                        1 => state.deferred.push(GuardAction::Steer(format!(
                            "You have called {tool} with the same arguments and got the same result {REPEAT_THRESHOLD} times in your last {REPEAT_WINDOW} calls. Repeating it will not change the result. Try a different approach; if you are stuck, write your final summary now with what you found and what blocked you."
                        ))),
                        2 => {
                            flags.looping.store(true, Ordering::SeqCst);
                            state.deferred.push(GuardAction::Steer(format!(
                                "You are still repeating the same {tool} call with the same result. Stop now and write your final summary of findings, and what blocked you, in your next message."
                            )));
                        }
                        _ => {
                            flags.looping.store(true, Ordering::SeqCst);
                            state.stopping = true;
                            state.deferred.push(GuardAction::Abort);
                        }
                    }
                    break;
                }
            }
            _ => {}
        }
    })
}

/// Ask a spawned subagent to wrap up shortly before its deadline.
///
/// `deadline_ms` is the same per-agent deadline the parent's lifeguard enforces
/// (the pool passes it as `--deadline-ms`). The parent widens its own budget
/// under load, so this always fires before the process is killed, whatever the
/// multiplier ends up being.
///
/// Unlike the turn cap, this is wall-clock and does not wait for a turn
/// boundary: the steer lands wherever the run happens to be, and the model sees
/// it at the start of its next turn.
fn deadline_wrap_up(
    session: &AgentSession,
    deadline_ms: u64,
    wrap_up_after: std::time::Duration,
    reached: Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    let left = std::time::Duration::from_millis(deadline_ms).saturating_sub(wrap_up_after);
    let target = session.clone();
    async_runtime().spawn(async move {
        tokio::time::sleep(wrap_up_after).await;
        // The time left, rounded up: "0 minutes" would read as already late.
        let mins = left.as_secs().div_ceil(60).max(1);
        let steer = target.steer(
            &format!(
                "You are {mins} minute(s) from your time limit for this task. Stop investigating \
                 or making changes now and write your final summary of findings and results in \
                 your next message."
            ),
            &[],
        );
        // Only claim the run was cut short if the steer actually landed.
        if steer.is_ok() {
            reached.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    })
}

/// The deadline of a detached run, which has no parent to kill it: at the deadline a run
/// still streaming is aborted, and `stopped` is set. A run that ended before the deadline
/// is left alone. The wrap-up steer comes from [`deadline_wrap_up`].
fn deadline_stop(
    session: &AgentSession,
    deadline_ms: u64,
    stopped: Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    let target = session.clone();
    async_runtime().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(deadline_ms)).await;
        if target.is_streaming() {
            stopped.store(true, std::sync::atomic::Ordering::SeqCst);
            target.abort().await;
        }
    })
}

/// A spawned subagent's turn cap: near it (90%) the agent is asked to wrap
/// up; at it the run is aborted.
///
/// hoocode's session listeners see agent events asynchronously (queued behind
/// the extension handlers), so its `turn_end` handler runs after the loop has
/// already collected the next turn's pending messages and started that turn.
/// hoocode listeners run synchronously; the steer/abort decided at `turn_end`
/// is therefore applied at the next `turn_start`, which is where hoocode's
/// lands: the wrap-up steer reaches the model one turn later, and the abort
/// stops the turn after the cap. If no further turn starts, hoocode's late
/// steer/abort have nothing left to act on either.
fn turn_limit(
    session: &AgentSession,
    cap: u64,
    reached: Arc<std::sync::atomic::AtomicBool>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
) -> hoocode_code_agent_session::SessionSubscription {
    use hoocode_agent_types::AgentEvent;
    use hoocode_code_agent_session::AgentSessionEvent;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    enum Deferred {
        Steer(String),
        Abort,
    }
    let wrap_up_at = (cap as f64 * 0.9).floor() as u64;
    let turns = AtomicU64::new(0);
    let warned = AtomicBool::new(false);
    let deferred: Mutex<Vec<Deferred>> = Mutex::new(Vec::new());
    let target = session.clone();
    session.subscribe(move |event| {
        let AgentSessionEvent::Agent(event) = event else {
            return;
        };
        match event {
            AgentEvent::TurnStart => {
                let actions = std::mem::take(&mut *deferred.lock().unwrap_or_else(|e| e.into_inner()));
                for action in actions {
                    match action {
                        Deferred::Steer(text) => {
                            let _ = target.steer(&text, &[]);
                        }
                        Deferred::Abort => {
                            stopped.store(true, Ordering::SeqCst);
                            let session = target.clone();
                            async_runtime().spawn(async move { session.abort().await });
                        }
                    }
                }
            }
            AgentEvent::TurnEnd { .. } => {
                let turns = turns.fetch_add(1, Ordering::SeqCst) + 1;
                let mut deferred = deferred.lock().unwrap_or_else(|e| e.into_inner());
                if turns >= cap {
                    if !reached.swap(true, Ordering::SeqCst) {
                        deferred.push(Deferred::Abort);
                    }
                    return;
                }
                if wrap_up_at >= 1
                    && wrap_up_at < cap
                    && turns >= wrap_up_at
                    && !warned.swap(true, Ordering::SeqCst)
                {
                    deferred.push(Deferred::Steer(format!(
                        "You are at turn {turns} of your {cap}-turn limit. Stop investigating or making changes now and write your final summary of findings and results in your next message."
                    )));
                }
            }
            _ => {}
        }
    })
}

/// Write the queued `--mode json` lines.
fn write_lines(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    output: &mut dyn Write,
) -> std::io::Result<()> {
    while let Ok(line) = rx.try_recv() {
        output.write_all(line.as_bytes())?;
    }
    output.flush()
}

/// The startup resource listing for the interactive mode, from the concrete
/// resource loader and the agent registry.
fn resource_listing(
    session: &AgentSession,
) -> hoocode_code_tui_app::resource_display::ResourceListing {
    use hoocode_code_tui_app::resource_display::{ListedItem, ResourceListing};
    let cwd = session.cwd().to_string_lossy().into_owned();
    let quiet_startup = session.settings().quiet_startup();
    let mut listing = ResourceListing {
        cwd: cwd.clone(),
        quiet_startup,
        ship: session.model().map(|model| model.id),
        ..Default::default()
    };
    if let Some(resources) = last_resources() {
        let loader = resources.loader();
        let skills = loader.skills();
        listing.skills = skills
            .skills
            .iter()
            .map(|s| ListedItem {
                name: s.name.clone(),
                path: s.file_path.clone(),
                source_info: Some(s.source_info.clone()),
            })
            .collect();
        listing.skill_diagnostics = skills.diagnostics;
        let prompts = loader.prompts();
        listing.templates = prompts
            .prompts
            .iter()
            .map(|p| ListedItem {
                name: p.name.clone(),
                path: p.file_path.clone(),
                source_info: Some(p.source_info.clone()),
            })
            .collect();
        listing.prompt_diagnostics = prompts.diagnostics;
        let context = loader.agents_files();
        listing.context_files = context.agents_files;
        listing.context_warnings = context.warnings;
    }
    // A theme file that did not load, or a theme name that is not one.
    listing.theme_diagnostics = hoocode_code_tui_theme::theme_warnings()
        .into_iter()
        .map(|message| {
            hoocode_code_resources::diagnostics::ResourceDiagnostic::warning(message, None)
        })
        .collect();
    // Dispatchable agents only when the Agent tool is on.
    if session.get_active_tool_names().iter().any(|t| t == "Agent") {
        let registry = hoocode_code_resources::agent_registry::load_agent_registry(
            &hoocode_code_resources::agent_registry::LoadAgentRegistryOptions::new(cwd),
        );
        listing.agents = registry
            .list()
            .iter()
            .map(|a| (a.name.clone(), a.description.clone()))
            .collect();
    }
    listing
}

/// main.ts's semantic-index start, as far as hoocode has it: the binary is
/// looked up (the setting, `PATH`, the agent's `bin/`) and, missing, reported
/// unavailable on the footer. Indexing itself is deferred (12.4), so a found
/// binary settles as skipped.
fn start_semantic_index(args: &Args, session: &AgentSession) {
    use hoocode_code_tui_app::embsearch_progress::{report_embsearch_progress, EmbsearchState};
    // Only an explicit opt-in (the flag, or the key in a settings file) gets a
    // status line: the merged default is on, but this build has no indexer, so
    // a default start stays silent.
    let (enabled, configured) = {
        let settings = session.settings();
        let explicit = args.enable_semantic_index.or_else(|| {
            let in_file = settings
                .global_settings()
                .contains_key("enableSemanticIndex")
                || settings
                    .project_settings()
                    .contains_key("enableSemanticIndex");
            in_file.then(|| settings.enable_semantic_index())
        });
        (explicit == Some(true), settings.embsearch_binary_path())
    };
    if !enabled {
        return;
    }
    let exe = if cfg!(windows) {
        "embsearch.exe"
    } else {
        "embsearch"
    };
    let found = configured.is_some()
        || std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(exe).is_file()));
    let state = if found {
        EmbsearchState::Skipped {
            reason: "semantic indexing is not available in this build".into(),
        }
    } else {
        EmbsearchState::Unavailable {
            reason: "embsearch binary not found (PATH or embsearchBinaryPath setting)".into(),
        }
    };
    report_embsearch_progress(&state, true, &mut |_| {});
}

/// Run the interactive mode on the TUI (`InteractiveMode`).
pub fn run_interactive_mode(
    args: &Args,
    _output: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, RuntimeError> {
    // One credential store for the session and `/login`/`/logout`.
    let auth = load_auth();
    let (session_runtime, diagnostics) = build_session_runtime(args, auth.clone(), true);
    let session = session_runtime.session().clone();
    let color = crate::Env::detect().color;
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let home = hoocode_home::home_dir();
    let mut messages = args.messages.clone();
    let (initial_message, initial_images) = match crate::initial_message::prepare_initial_message(
        &args.file_args,
        &mut messages,
        None,
        session.settings().image_auto_resize(),
        &cwd,
        home.as_deref(),
    ) {
        Ok(prepared) => prepared,
        Err(message) => {
            writeln!(err, "{}", crate::red(color, &message))?;
            return Ok(1);
        }
    };
    report_diagnostics(err, color, &diagnostics)?;
    if diagnostics
        .iter()
        .any(|(kind, _)| *kind == DiagnosticKind::Error)
    {
        return Err(RuntimeError::Setup("invalid model options".into()));
    }
    start_semantic_index(args, &session);
    // The version check runs on the IO runtime; the TUI polls its result.
    let update_notice = hoocode_code_update::start_startup_check(
        &async_runtime(),
        hoocode_code_paths::VERSION,
        hoocode_code_update::check_enabled(
            true,
            hoocode_code_paths::is_offline_mode(),
            session.settings().check_for_updates(),
        ),
    );

    let result = hoocode_code_tui_app::mode::run_interactive(
        hoocode_code_tui_app::mode::InteractiveOptions {
            session,
            session_runtime: Some(session_runtime),
            runtime: async_runtime(),
            listing: Box::new(resource_listing),
            auth_storage: auth,
            version: hoocode_code_paths::VERSION.to_string(),
            verbose: args.verbose == Some(true),
            initial_message,
            initial_images,
            initial_messages: messages,
            // The stderr lines above sit behind the alternate screen; the
            // startup warnings (a bad setting value) show in the transcript too.
            startup_warnings: diagnostics
                .iter()
                .filter(|(kind, _)| *kind == DiagnosticKind::Warning)
                .map(|(_, message)| message.clone())
                .collect(),
            model_fallback_message: None,
            terminal: None,
            perf_log: args.perf_log.as_ref().map(std::path::PathBuf::from),
            update_notice,
        },
    )
    .map(|()| 0)
    .map_err(RuntimeError::Setup);
    // Root session end (TUI quit): the helpers get `hoocode/sessionEnding` before exit.
    shutdown_native_blocking();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_code_settings::{ImageUse, Settings};

    #[test]
    fn a_subagent_child_keeps_the_base_guidelines_and_a_user_body_is_unchanged() {
        assert_eq!(
            child_system_prompt("Be a reviewer.".into(), true),
            format!(
                "Be a reviewer.\n\n{}",
                hoocode_code_prompts::base_guidelines_block()
            )
        );
        assert_eq!(child_system_prompt("Be terse.".into(), false), "Be terse.");
    }

    #[test]
    fn an_image_limit_is_kept_apart_from_chat_health() {
        // A provider name of its own: the record is process-wide.
        let provider = "image-health-test";
        let health = ProviderImageHealth;
        assert_eq!(health.limit(provider), None);

        health.limited(provider, "429 daily images used");
        let limit = health.limit(provider).expect("in force");
        assert_eq!(limit.message, "429 daily images used");
        assert!(limit.retry_in <= provider_health::PROVIDER_EXHAUSTION_TTL);
        // Subagents read this key: the image limit is not there.
        assert_eq!(provider_health::get_provider_exhaustion(provider), None);

        // A chat limit is not an image limit, and an image that worked does not clear it.
        health.worked(provider);
        assert_eq!(health.limit(provider), None);
        provider_health::mark_provider_exhausted(provider, "chat quota");
        assert_eq!(health.limit(provider), None);
        health.worked(provider);
        assert!(provider_health::get_provider_exhaustion(provider).is_some());
        provider_health::clear_provider_exhaustion(provider);
    }

    #[test]
    fn the_delegation_block_follows_the_agent_tool_gate() {
        // Light mode, a disabled setting or the depth cap: no Agent tool, so no block.
        assert!(subagents_allowed(false, true, true));
        assert!(!subagents_allowed(true, true, true));
        assert!(!subagents_allowed(false, false, true));
        assert!(!subagents_allowed(false, true, false));
    }

    #[test]
    fn approval_note_names_only_the_approval_tools_that_ran() {
        let mcp = ToolOrigin::Mcp {
            server: "fs".into(),
            tool: "list".into(),
            plugin: None,
        };
        let plugin = ToolOrigin::Plugin {
            plugin: "web".into(),
            tool: "WebFetch".into(),
        };
        // A plugin tool named `Write` is not a built-in approval tool, and an MCP tool needs
        // approval by its origin, not by its name.
        let ran: std::collections::BTreeMap<String, ToolOrigin> = [
            ("Read".to_string(), ToolOrigin::BuiltIn),
            ("Write".to_string(), ToolOrigin::BuiltIn),
            ("mcp__fs__list".to_string(), mcp),
            ("Shell".to_string(), ToolOrigin::BuiltIn),
            ("Lookup".to_string(), plugin.clone()),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            ungated_run_note("--print", &ran).as_deref(),
            Some("Note: --print does not ask for tool approval; these tools ran without it: Shell, Write, mcp__fs__list. Its subagents get the same answer from these rules: their tools that need approval run too.")
        );
        let read_only: std::collections::BTreeMap<String, ToolOrigin> = [
            ("Read".to_string(), ToolOrigin::BuiltIn),
            ("Lookup".to_string(), plugin),
        ]
        .into_iter()
        .collect();
        assert_eq!(ungated_run_note("--mode json", &read_only), None);
        assert_eq!(ungated_run_note("--mode json", &Default::default()), None);
    }

    /// A session over in-memory settings, models and session, in `/w`.
    fn prompt_for(argv: &[&str]) -> (String, Vec<String>) {
        prompt_for_mode(argv, false)
    }

    fn prompt_for_mode(argv: &[&str], interactive: bool) -> (String, Vec<String>) {
        let args = crate::args::parse_args(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let agent_dir = tempfile::tempdir().unwrap();
        let (session, _) = assemble_session(
            &args,
            std::path::PathBuf::from("/w"),
            agent_dir.path().to_path_buf(),
            SettingsManager::in_memory(Default::default()),
            hoocode_code_models::ModelRegistry::in_memory(),
            Arc::new(hoocode_code_models::NoAuth),
            SessionManager::in_memory("/w"),
            ModelOptions::default(),
            None,
            interactive,
            None,
            &hoocode_code_plugins::PluginSet::default(),
            &mut Diagnostics::new(),
            false,
            AutoNameMode::Off,
        );
        (session.system_prompt(), session.get_active_tool_names())
    }

    /// A terminal that records what is drawn and types a script of keys.
    struct ScriptedTerminal {
        script: Vec<(u64, &'static str)>,
        output: Arc<Mutex<String>>,
        title: Arc<Mutex<String>>,
    }

    impl hoocode_tui_terminal::Terminal for ScriptedTerminal {
        fn start(
            &mut self,
            mut on_input: Box<dyn FnMut(&str) + Send>,
            _on_resize: Box<dyn FnMut() + Send>,
        ) {
            let script = std::mem::take(&mut self.script);
            hoocode_runtime::spawn_thread("hoocode-cli-worker", move || {
                for (delay, keys) in script {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                    on_input(keys);
                }
            });
        }
        fn stop(&mut self) {}
        fn drain_input(&mut self, _max: std::time::Duration, _idle: std::time::Duration) {}
        fn write(&mut self, data: &str) {
            self.output.lock().unwrap().push_str(data);
        }
        fn columns(&self) -> u16 {
            80
        }
        fn rows(&self) -> u16 {
            30
        }
        fn kitty_protocol_active(&self) -> bool {
            false
        }
        fn move_by(&mut self, _lines: i32) {}
        fn hide_cursor(&mut self) {}
        fn show_cursor(&mut self) {}
        fn clear_line(&mut self) {}
        fn clear_from_cursor(&mut self) {}
        fn clear_screen(&mut self) {}
        fn set_title(&mut self, title: &str) {
            *self.title.lock().unwrap() = title.to_string();
        }
        fn set_progress(&mut self, _active: bool) {}
    }

    #[test]
    fn interactive_mode_draws_the_idle_screen_takes_input_and_exits_on_ctrl_d() {
        let args = crate::args::parse_args(&[]);
        let agent_dir = tempfile::tempdir().unwrap();
        let (session, _) = assemble_session(
            &args,
            std::path::PathBuf::from("/w"),
            agent_dir.path().to_path_buf(),
            SettingsManager::in_memory(Default::default()),
            hoocode_code_models::ModelRegistry::in_memory(),
            Arc::new(hoocode_code_models::NoAuth),
            SessionManager::in_memory("/w"),
            ModelOptions::default(),
            None,
            true,
            None,
            &hoocode_code_plugins::PluginSet::default(),
            &mut Diagnostics::new(),
            false,
            AutoNameMode::Off,
        );
        let output = Arc::new(Mutex::new(String::new()));
        let title = Arc::new(Mutex::new(String::new()));
        let terminal = ScriptedTerminal {
            // No model, so the Log in pane opens first: Esc leaves it. Then type,
            // clear with ctrl+c, then leave with ctrl+d on the empty prompt and
            // end the shift on the card that quit raises.
            script: vec![
                (200, "\x1b"),
                (300, "hi"),
                (100, "\x03"),
                (600, "\x04"),
                (150, "\r"),
            ],
            output: output.clone(),
            title: title.clone(),
        };
        let result = hoocode_code_tui_app::mode::run_interactive(
            hoocode_code_tui_app::mode::InteractiveOptions {
                session,
                session_runtime: None,
                runtime: async_runtime(),
                listing: Box::new(resource_listing),
                auth_storage: Arc::new(AuthStorage::in_memory([])),
                version: "0.0.1".into(),
                verbose: false,
                initial_message: None,
                initial_images: Vec::new(),
                initial_messages: Vec::new(),
                model_fallback_message: None,
                startup_warnings: Vec::new(),
                terminal: Some(Box::new(terminal)),
                perf_log: None,
                update_notice: None,
            },
        );
        assert!(result.is_ok());
        let drawn = hoocode_tui_util::strip_vt_control_characters(&output.lock().unwrap());
        assert!(drawn.contains(" › "), "{drawn}");
        assert!(drawn.contains(" hoocode v0.0.1"), "{drawn}");
        assert!(drawn.contains("hi"), "{drawn}");
        assert_eq!(*title.lock().unwrap(), "HooCode - w");
    }

    /// `--no-builtin-tools` (hoocode-ts `noTools: "builtin"`, regression #3592):
    /// the built-in tools go, the extension-registered ones stay active
    /// (AskUserQuestion is hoocode-ts's ask_options).
    #[test]
    fn no_builtin_tools_keeps_the_extension_tools() {
        const BUILTIN: [&str; 5] = ["Read", "Shell", "Edit", "Write", "CodeSearch"];
        // Interactive, where the Cron tools exist.
        let (_, default) = prompt_for_mode(&[], true);
        let (_, tools) = prompt_for_mode(&["-nbt"], true);
        assert!(tools.contains(&"AskUserQuestion".to_string()), "{tools:?}");
        // The Cron tools are extension tools in hoocode-ts too (`loop`), so they stay on.
        for cron in ["CronCreate", "CronList", "CronDelete"] {
            assert!(
                tools.contains(&cron.to_string()),
                "{cron} missing: {tools:?}"
            );
        }
        assert!(!tools.is_empty());
        for name in BUILTIN {
            assert!(
                !tools.contains(&name.to_string()),
                "{name} stays active: {tools:?}"
            );
        }
        let expected: Vec<String> = default
            .into_iter()
            .filter(|t| !BUILTIN.contains(&t.as_str()))
            .collect();
        assert_eq!(tools, expected);
    }

    #[test]
    fn light_mode_uses_the_terse_prompt_and_the_four_light_tools() {
        let (prompt, tools) = prompt_for(&["--light"]);
        let date = chrono::Local::now().format("%Y-%m-%d");
        assert_eq!(
            prompt,
            format!(
                "{}\n\nCurrent date: {date}\nCurrent working directory: /w",
                hoocode_code_prompts::LIGHT_SYSTEM_PROMPT
            )
        );
        assert_eq!(tools, hoocode_code_tools::light::LIGHT_TOOL_NAMES);
        // --system-prompt still wins over the preset.
        let (prompt, _) = prompt_for(&["--light", "--system-prompt", "Custom."]);
        assert!(prompt.starts_with("Custom.\n\nCurrent date: "));
    }

    #[test]
    fn default_prompt_lists_tools_with_snippets() {
        let (prompt, tools) = prompt_for(&[]);
        assert!(prompt.starts_with("You are an expert coding assistant operating inside hoocode"));
        for line in [
            "Agent: delegate a self-contained task to a specialized subagent (choose via subagent_type)",
            "AgentOutput: check status / list / collect the results of background subagents (handles like explore#1)",
            "TodoWrite: Plan and track multi-step work as a live todo list (use proactively; replaces the whole list each call)",
        ] {
            assert!(
                prompt.lines().any(|l| l.trim_start().starts_with(&format!("- {line}"))),
                "missing {line:?} in the tool list"
            );
        }
        assert!(
            prompt.contains("Available tools:"),
            "the tool list should still be there: {prompt}"
        );
        // The Cron tools have no prompt snippet, so hoocode-ts keeps them out of the list.
        assert!(
            !prompt.contains("CronCreate:") && !prompt.contains("CronList:"),
            "Cron tools must not be in the system prompt's tool list: {prompt}"
        );
        assert!(
            prompt.lines().any(|l| l.trim() == "Guidelines:"),
            "the list must run into the guidelines"
        );
        assert_eq!(
            tools,
            [
                "Read",
                "Shell",
                "Edit",
                "Write",
                "CodeSearch",
                "AskUserQuestion",
                "Agent",
                "AgentOutput",
                "SessionSpawn",
                "TodoWrite"
            ]
        );
        // Not interactive: no background jobs, so no job tools and no hint.
        assert!(!prompt.contains("run_in_background"), "{prompt}");
    }

    /// Only the interactive TUI ticks the scheduler. A print, json (subagent)
    /// or rpc run has no tick, so a task the model created there would never
    /// fire: the tools are not offered.
    #[test]
    fn the_cron_tools_exist_only_in_an_interactive_session() {
        let cron = ["CronCreate", "CronList", "CronDelete"];
        let (_, headless) = prompt_for_mode(&[], false);
        for name in cron {
            assert!(!headless.iter().any(|t| t == name), "{name}: {headless:?}");
        }
        let (_, interactive) = prompt_for_mode(&[], true);
        let at = interactive
            .iter()
            .position(|t| t == "AskUserQuestion")
            .unwrap();
        assert_eq!(interactive[at + 1..at + 4], cron, "{interactive:?}");
    }

    #[test]
    fn an_interactive_session_gets_background_shell_jobs_by_default() {
        // Inside a subagent (this suite run by one) jobs are off by design.
        if std::env::var_os("HOOCODE_SUBAGENT_DEPTH").is_some() {
            return;
        }
        let (prompt, tools) = prompt_for_mode(&[], true);
        assert!(tools.iter().any(|t| t == "ShellOutput"), "{tools:?}");
        assert!(tools.iter().any(|t| t == "ShellKill"), "{tools:?}");
        assert!(
            prompt.contains("run_in_background: true"),
            "the Shell guideline should point at background jobs: {prompt}"
        );
        // Each job tool has its own line, and the name is not repeated in it.
        for line in [
            "ShellOutput: read a background Shell job's output (job-N ids); wait: true blocks until it ends",
            "ShellKill: stop a background Shell job (job-N ids)",
        ] {
            assert!(
                prompt.lines().any(|l| l.trim() == format!("- {line}")),
                "missing {line:?} in the tool list: {prompt}"
            );
        }
        assert!(
            !prompt.contains("ShellOutput: ShellOutput")
                && !prompt.contains("ShellKill: ShellKill"),
            "{prompt}"
        );
        // The model is told not to sleep in a foreground Shell to wait.
        assert!(
            prompt.contains("ShellOutput with wait: true"),
            "the Shell guideline should name the wait: {prompt}"
        );
    }

    fn models_json_registry() -> ModelRegistry {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"providers": {"mock": {"baseUrl": "http://127.0.0.1:1/v1", "api": "openai-completions", "apiKey": "k", "models": [{"id": "mock-model", "reasoning": true}, {"id": "mock-mini"}]}}}"#,
        )
        .unwrap();
        ModelRegistry::create(path)
    }

    fn settings(provider: Option<&str>, model: Option<&str>) -> SettingsManager {
        let mut map = serde_json::Map::new();
        if let Some(provider) = provider {
            map.insert("defaultProvider".into(), provider.into());
        }
        if let Some(model) = model {
            map.insert("defaultModel".into(), model.into());
        }
        SettingsManager::in_memory(map)
    }

    fn options_for(
        argv: &[&str],
        scoped: Vec<ResolvedScoped>,
        s: &SettingsManager,
    ) -> (ModelOptions, Diagnostics) {
        let args = crate::args::parse_args(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let mut diagnostics = Diagnostics::new();
        let options = model_options(
            &args,
            scoped,
            false,
            &models_json_registry(),
            s,
            &mut diagnostics,
        );
        (options, diagnostics)
    }

    fn id(options: &ModelOptions) -> Option<String> {
        options
            .model
            .as_ref()
            .map(|m| format!("{}/{}", m.provider, m.id))
    }

    #[test]
    fn model_flag_resolves_patterns_and_thinking_shorthand() {
        let none = settings(None, None);
        let (o, d) = options_for(&["--model", "mock/mini:high"], vec![], &none);
        assert_eq!(id(&o).as_deref(), Some("mock/mock-mini"));
        assert_eq!(o.thinking_level, Some(ThinkingLevel::High));
        assert!(d.is_empty());
        // --thinking wins over the shorthand.
        let (o, _) = options_for(
            &["--model", "mock-mini:high", "--thinking", "low"],
            vec![],
            &none,
        );
        assert_eq!(o.thinking_level, Some(ThinkingLevel::Low));
        // Unknown model: the resolver's error becomes a diagnostic.
        let (o, d) = options_for(&["--model", "nope-nothing"], vec![], &none);
        assert!(o.model.is_none());
        assert_eq!(d[0].0, DiagnosticKind::Error);
        assert!(d[0].1.contains("Model \"nope-nothing\" not found"));
    }

    #[test]
    fn scoped_models_prefer_the_saved_default_then_the_first() {
        let registry = models_json_registry();
        let scoped: Vec<ResolvedScoped> = ["mock-model", "mock-mini"]
            .iter()
            .map(|id| ResolvedScoped {
                model: registry.find("mock", id).unwrap().clone(),
                alias: None,
                category: None,
                effort: None,
            })
            .collect();
        let (o, _) = options_for(
            &[],
            scoped.clone(),
            &settings(Some("mock"), Some("mock-mini")),
        );
        assert_eq!(id(&o).as_deref(), Some("mock/mock-mini"));
        let (o, _) = options_for(&[], scoped.clone(), &settings(None, None));
        assert_eq!(id(&o).as_deref(), Some("mock/mock-model"));
        assert_eq!(o.scoped_models.len(), 2);
    }

    /// Credentials for the test registry's `mock` provider.
    struct KeyedAuth;

    impl AuthLookup for KeyedAuth {
        fn api_key(&self, _provider: &str) -> Option<String> {
            Some("k".into())
        }
    }

    fn saved_scope() -> serde_json::Value {
        serde_json::json!([
            {"model": "mock/mock-model", "effort": "low", "category": "capable", "alias": "big"},
            {"model": "mock/mock-mini", "category": "cheap"}
        ])
    }

    fn settings_with_scope(agent_dir: &std::path::Path, cwd: &std::path::Path) -> SettingsManager {
        std::fs::create_dir_all(agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("settings.json"),
            serde_json::json!({"scopedModels": saved_scope()}).to_string(),
        )
        .unwrap();
        SettingsManager::create(cwd, agent_dir)
    }

    #[test]
    fn cli_models_entries_take_an_effort_and_no_category() {
        let high = cli_scope_entry("mock/mock-mini:high");
        assert_eq!(high.model, "mock/mock-mini");
        assert_eq!(high.effort.as_deref(), Some("high"));
        assert_eq!(high.category, None);
        assert_eq!(high.alias, None);
        // A suffix that is not a thinking level stays part of the id.
        let plain = cli_scope_entry("mock/mock-*");
        assert_eq!(plain.model, "mock/mock-*");
        assert_eq!(plain.effort, None);
    }

    #[test]
    fn models_flag_overrides_scoped_models_for_the_run_only() {
        let dir = tempfile::tempdir().unwrap();
        let agent_dir = dir.path().join("agent");
        let cwd = dir.path().join("project");
        let mut settings = settings_with_scope(&agent_dir, &cwd);
        let file_before = std::fs::read_to_string(agent_dir.join("settings.json")).unwrap();

        apply_models_flag(&mut settings, &["mock/mock-mini:high".to_string()]);

        // The run sees only the flag's entry, with its effort.
        let run = settings.scoped_models().unwrap();
        assert_eq!(run.len(), 1);
        assert_eq!(run[0].model, "mock/mock-mini");
        assert_eq!(run[0].effort.as_deref(), Some("high"));
        // The saved list is still there in memory and on disk, untouched.
        let saved = settings.global_settings();
        assert_eq!(saved["scopedModels"], saved_scope());
        assert_eq!(
            std::fs::read_to_string(agent_dir.join("settings.json")).unwrap(),
            file_before
        );
    }

    #[test]
    fn models_flag_keeps_the_saved_image_tag() {
        let dir = tempfile::tempdir().unwrap();
        let agent_dir = dir.path().join("agent");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("settings.json"),
            serde_json::json!({"scopedModels": [
                {"model": "mock/mock-model", "category": "capable"},
                {"model": "mock/mock-mini", "image": "only"}
            ]})
            .to_string(),
        )
        .unwrap();
        let open = || SettingsManager::create(dir.path().join("project"), &agent_dir);
        let tags = |settings: &SettingsManager| -> Vec<(String, Option<ImageUse>)> {
            settings
                .scoped_models()
                .unwrap()
                .into_iter()
                .map(|e| (e.model, e.image))
                .collect()
        };

        // A flag that does not name the image model keeps its tag as an `only` entry.
        let mut settings = open();
        apply_models_flag(&mut settings, &["mock/mock-model".to_string()]);
        assert_eq!(
            tags(&settings),
            [
                ("mock/mock-model".to_string(), None),
                ("mock/mock-mini".to_string(), Some(ImageUse::Only)),
            ]
        );
        // Only the flag's model is in the chat scope.
        let chat: Vec<String> = settings
            .scoped_models()
            .unwrap()
            .into_iter()
            .filter(is_chat_entry)
            .map(|e| e.model)
            .collect();
        assert_eq!(chat, ["mock/mock-model"]);

        // A reload takes the tag from the file again.
        std::fs::write(
            agent_dir.join("settings.json"),
            serde_json::json!({"scopedModels": [
                {"model": "mock/mock-other", "image": "only"}
            ]})
            .to_string(),
        )
        .unwrap();
        settings.reload();
        assert_eq!(
            tags(&settings),
            [
                ("mock/mock-model".to_string(), None),
                ("mock/mock-other".to_string(), Some(ImageUse::Only)),
            ]
        );
        std::fs::write(
            agent_dir.join("settings.json"),
            serde_json::json!({"scopedModels": [
                {"model": "mock/mock-model", "category": "capable"},
                {"model": "mock/mock-mini", "image": "only"}
            ]})
            .to_string(),
        )
        .unwrap();

        // A flag that names the image model makes it `also`, with the flag's effort.
        let mut settings = open();
        apply_models_flag(&mut settings, &["mock/mock-mini:high".to_string()]);
        let run = settings.scoped_models().unwrap();
        assert_eq!(run.len(), 1);
        assert_eq!(run[0].image, Some(ImageUse::Also));
        assert_eq!(run[0].effort.as_deref(), Some("high"));

        // The saved file is unchanged.
        let saved = open();
        assert_eq!(
            tags(&saved)[1],
            ("mock/mock-mini".to_string(), Some(ImageUse::Only))
        );
    }

    #[test]
    fn model_flag_never_picks_an_image_only_model() {
        let registry = ModelRegistry::in_memory();
        let settings = SettingsManager::in_memory(Settings::new());
        for flag in [
            "agnes/agnes-image-2.5-flash",
            "cloudflare-workers-ai/@cf/black-forest-labs/flux-2-klein-4b",
            "magic-hour/ltx-2.5",
        ] {
            let args = Args {
                model: Some(flag.into()),
                ..Default::default()
            };
            let mut diagnostics = Diagnostics::default();
            let options = model_options(
                &args,
                Vec::new(),
                false,
                &registry,
                &settings,
                &mut diagnostics,
            );
            assert_eq!(options.model, None, "{flag}");
            assert!(!diagnostics.is_empty(), "{flag}");
        }
    }

    #[test]
    fn run_scope_resolves_the_saved_list_without_the_flag() {
        let registry = models_json_registry();
        let dir = tempfile::tempdir().unwrap();
        let settings = settings_with_scope(&dir.path().join("agent"), &dir.path().join("p"));
        let mut diagnostics = Diagnostics::new();
        let scope = resolve_run_scope(&settings, &registry, &KeyedAuth, &mut diagnostics);
        assert!(diagnostics.is_empty());
        assert_eq!(scope.len(), 2);
        assert_eq!(scope[0].alias.as_deref(), Some("big"));
        assert_eq!(
            scope[0].category,
            Some(hoocode_code_settings::ModelCategoryName::Capable)
        );
        assert_eq!(scope[0].effort, Some(ThinkingLevel::Low));
        assert_eq!(scope[1].effort, None);
    }

    /// Port of the pin's `test/transcript-thinking-order.test.ts`: a thinking
    /// trace renders above the tool calls it led to. The TS test borrows
    /// `renderSessionContext` onto a fake mode and counts chain components;
    /// here the real interactive mode draws a seeded session and the drawn
    /// transcript is read (a run's chains show as their tool rows).
    mod transcript_thinking_order {
        use super::*;
        use hoocode_agent_types::AgentMessage;
        use serde_json::json;

        fn think_then_call(thinking: &str, id: &str, query: &str) -> AgentMessage {
            serde_json::from_value(json!({
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": thinking, "thinkingSignature": ""},
                    {"type": "toolCall", "id": id, "name": "CodeSearch", "arguments": {"query": query}},
                ],
                "api": "test-api", "provider": "test-provider", "model": "test-model",
                "stopReason": "toolUse", "timestamp": 0,
            }))
            .unwrap()
        }

        fn tool_result(id: &str, text: &str) -> AgentMessage {
            serde_json::from_value(json!({
                "role": "toolResult", "toolCallId": id, "toolName": "CodeSearch",
                "content": [{"type": "text", "text": text}], "isError": false, "timestamp": 0,
            }))
            .unwrap()
        }

        fn two_turns() -> Vec<AgentMessage> {
            vec![
                think_then_call("TRACE_ONE, before the first call", "call-1", "QUERY_ONE"),
                tool_result("call-1", "RESULT_ONE"),
                think_then_call("TRACE_TWO, before the second call", "call-2", "QUERY_TWO"),
                tool_result("call-2", "RESULT_TWO"),
            ]
        }

        /// The transcript as first drawn, one row per line, ANSI stripped.
        fn draw(messages: Vec<AgentMessage>, settings: serde_json::Value) -> Vec<String> {
            let mut manager = SessionManager::in_memory("/w");
            for message in messages {
                manager.append_message(message);
            }
            draw_session(manager, settings)
        }

        /// The transcript of a session as built by `manager`, one row per line.
        fn draw_session(manager: SessionManager, settings: serde_json::Value) -> Vec<String> {
            // These tests read the inline layout, rows counted from the top of
            // the screen. Full-screen (the HUD row, the body) is on by default,
            // so the inline layout is asked for here unless a test says otherwise.
            let mut settings = settings;
            if let Some(map) = settings.as_object_mut() {
                map.entry("fullscreen")
                    .or_insert(serde_json::Value::Bool(false));
            }
            let args = crate::args::parse_args(&[]);
            let agent_dir = tempfile::tempdir().unwrap();
            let (session, _) = assemble_session(
                &args,
                std::path::PathBuf::from("/w"),
                agent_dir.path().to_path_buf(),
                SettingsManager::in_memory(settings.as_object().unwrap().clone()),
                hoocode_code_models::ModelRegistry::in_memory(),
                Arc::new(hoocode_code_models::NoAuth),
                manager,
                ModelOptions::default(),
                None,
                true,
                None,
                &hoocode_code_plugins::PluginSet::default(),
                &mut Diagnostics::new(),
                false,
                AutoNameMode::Off,
            );
            let output = Arc::new(Mutex::new(String::new()));
            let terminal = ScriptedTerminal {
                // Esc leaves the first-run Log in pane; ctrl+d raises the
                // end-of-shift card; enter ends the shift.
                script: vec![(200, "\x1b"), (400, "\x04"), (150, "\r")],
                output: output.clone(),
                title: Arc::new(Mutex::new(String::new())),
            };
            hoocode_code_tui_app::mode::run_interactive(
                hoocode_code_tui_app::mode::InteractiveOptions {
                    session,
                    session_runtime: None,
                    runtime: async_runtime(),
                    listing: Box::new(resource_listing),
                    auth_storage: Arc::new(AuthStorage::in_memory([])),
                    version: "0.0.1".into(),
                    verbose: false,
                    initial_message: None,
                    initial_images: Vec::new(),
                    initial_messages: Vec::new(),
                    model_fallback_message: None,
                    startup_warnings: Vec::new(),
                    terminal: Some(Box::new(terminal)),
                    perf_log: None,
                    update_notice: None,
                },
            )
            .unwrap();
            let drawn = hoocode_tui_util::strip_vt_control_characters(&output.lock().unwrap());
            drawn
                .split("\n")
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect()
        }

        fn line_of(lines: &[String], needle: &str) -> Option<usize> {
            lines.iter().position(|l| l.contains(needle))
        }

        fn at(lines: &[String], needle: &str) -> usize {
            line_of(lines, needle)
                .unwrap_or_else(|| panic!("{needle} not drawn:\n{}", lines.join("\n")))
        }

        #[test]
        fn peek_draws_each_trace_above_the_call_it_led_to() {
            // M4 hides thinking by default, so the trace bodies are asked
            // for here; the trace-above-call ordering is what this test owns.
            let lines = draw(two_turns(), json!({"hideThinkingBlock": false}));
            // The second trace is above its own call, not below it, and
            // below the first call. The trace does not split the run: both
            // calls stay in one chain (thinking never splits a chain).
            assert!(at(&lines, "TRACE_ONE") < at(&lines, "QUERY_ONE"));
            assert!(at(&lines, "QUERY_ONE") < at(&lines, "TRACE_TWO"));
            assert!(at(&lines, "TRACE_TWO") < at(&lines, "QUERY_TWO"));
        }

        #[test]
        fn a_folded_trace_sits_above_its_call_in_one_run() {
            let lines = draw(two_turns(), json!({"hideThinkingBlock": true}));
            // M4 folds thinking to a header-only Think row (`✻ thought`),
            // which carries no `Thinking...` label. The scripted output
            // holds every repaint (the settled frame and the quit card),
            // so the ordering is read off the final frame: last
            // occurrences, not a total count across frames.
            let last = |needle: &str| {
                lines
                    .iter()
                    .rposition(|l| l.contains(needle))
                    .unwrap_or_else(|| panic!("{needle} not drawn:\n{}", lines.join("\n")))
            };
            let (t1, q1, t2, q2) = (
                last("TRACE_ONE"),
                last("QUERY_ONE"),
                last("TRACE_TWO"),
                last("QUERY_TWO"),
            );
            assert!(t1 < q1, "{}", lines.join("\n"));
            assert!(q1 < t2, "{}", lines.join("\n"));
            assert!(t2 < q2, "{}", lines.join("\n"));
        }

        /// The plan is the session's last TodoWrite, and a compaction does not
        /// hide it: the compacted context drops the call, the branch keeps it.
        #[test]
        fn a_plan_written_before_a_compaction_is_restored_on_resume() {
            let assistant = |content: serde_json::Value, stop: &str| -> AgentMessage {
                serde_json::from_value(json!({
                    "role": "assistant", "content": content,
                    "api": "test-api", "provider": "test-provider", "model": "test-model",
                    "stopReason": stop, "timestamp": 0,
                }))
                .unwrap()
            };
            let todo = assistant(
                json!([{"type": "toolCall", "id": "todo-1", "name": "TodoWrite",
                "arguments": {"todos": [
                    {"content": "PLAN_READ_THE_SPEC", "status": "completed"},
                    {"content": "PLAN_SHIP_IT", "status": "pending"},
                ]}}]),
                "toolUse",
            );
            let mut manager = SessionManager::in_memory("/w");
            manager.append_message(
                serde_json::from_value(json!({
                    "role": "user", "content": "build it", "timestamp": 0,
                }))
                .unwrap(),
            );
            manager.append_message(todo);
            manager.append_message(tool_result("todo-1", "Plan updated"));
            manager.append_message(assistant(
                json!([{"type": "text", "text": "Plan set."}]),
                "stop",
            ));
            let kept = manager.append_message(
                serde_json::from_value(json!({
                    "role": "user", "content": "keep going", "timestamp": 0,
                }))
                .unwrap(),
            );
            manager.append_compaction(
                "Summary of the work so far",
                kept,
                1000,
                None,
                None,
                None,
                None,
            );
            manager.append_message(assistant(
                json!([{"type": "text", "text": "Done."}]),
                "stop",
            ));

            hoocode_code_task_store::task_store().clear();
            draw_session(manager, json!({}));
            let titles: Vec<String> = hoocode_code_task_store::task_store()
                .list()
                .into_iter()
                .filter(|t| t.is_plan_item())
                .map(|t| t.title)
                .collect();
            assert!(
                titles.iter().any(|t| t.contains("PLAN_READ_THE_SPEC")),
                "{titles:?}"
            );
            assert!(
                titles.iter().any(|t| t.contains("PLAN_SHIP_IT")),
                "{titles:?}"
            );
        }

        #[test]
        fn speaking_is_still_a_boundary_on_its_own() {
            let spoken: AgentMessage = serde_json::from_value(json!({
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "SPOKEN"},
                    {"type": "toolCall", "id": "call-2", "name": "CodeSearch", "arguments": {"query": "QUERY_TWO"}},
                ],
                "api": "test-api", "provider": "test-provider", "model": "test-model",
                "stopReason": "toolUse", "timestamp": 0,
            }))
            .unwrap();
            let lines = draw(
                vec![
                    think_then_call("TRACE", "call-1", "QUERY_ONE"),
                    tool_result("call-1", "RESULT"),
                    spoken,
                    tool_result("call-2", "RESULT_TWO"),
                ],
                json!({}),
            );
            // Two chains of one call each, the spoken text between them: two
            // rows (`● CodeSearch <query>`), not one row naming both calls.
            assert!(
                !lines
                    .iter()
                    .any(|l| l.contains("QUERY_ONE") && l.contains("QUERY_TWO")),
                "{}",
                lines.join("\n")
            );
            // The scripted output holds every repaint (the settled frame and
            // the quit card), so the rows are read off the final frame: the
            // last occurrences, not a total count.
            let last = |needle: &str| {
                lines
                    .iter()
                    .rposition(|l| l.contains(needle))
                    .unwrap_or_else(|| panic!("{needle} not drawn:\n{}", lines.join("\n")))
            };
            let (one, spoken_at, two) = (last("QUERY_ONE"), last("SPOKEN"), last("QUERY_TWO"));
            assert!(one < spoken_at && spoken_at < two, "{}", lines.join("\n"));
        }
    }
}

#[cfg(test)]
mod mcp_wanted_tests {
    use super::{ext_tools_wanted, mcp_wanted, Args};

    fn args(argv: &[&str]) -> Args {
        crate::args::parse_args(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn servers_start_only_where_the_tool_list_can_use_them() {
        // No tool list: the process has every tool, MCP included.
        assert!(mcp_wanted(&args(&[]), false));
        // A list with an MCP tool's name, or a selector for MCP (a subagent that names one).
        assert!(mcp_wanted(&args(&["--tools", "Read,mcp__x__echo"]), false));
        assert!(mcp_wanted(&args(&["--tools", "Read,mcp:x"]), false));
        // A list without one, `--no-tools`, and light mode start nothing.
        assert!(!mcp_wanted(&args(&["--tools", "Read"]), false));
        // A plugin selector takes no MCP tool: plugin MCP servers are not started for it.
        assert!(!mcp_wanted(&args(&["--tools", "Read,plugin:web"]), false));
        assert!(!mcp_wanted(&args(&["--no-tools"]), false));
        assert!(!mcp_wanted(&args(&[]), true));
    }

    #[test]
    fn plugin_components_load_only_where_the_tool_list_can_use_them() {
        assert!(ext_tools_wanted(&args(&[]), false));
        // A selector for a plugin, or a bare name (which may be a plugin's tool).
        assert!(ext_tools_wanted(&args(&["--tools", "plugin:web"]), false));
        assert!(ext_tools_wanted(&args(&["--tools", "WebFetch"]), false));
        // Only an MCP tool or MCP selector: no component is needed.
        assert!(!ext_tools_wanted(
            &args(&["--tools", "mcp__x__echo,mcp:x"]),
            false
        ));
        assert!(!ext_tools_wanted(&args(&["--tools", "WebFetch"]), true));
        assert!(!ext_tools_wanted(&args(&["--no-tools"]), false));
    }
}

#[cfg(test)]
mod plugin_tool_gate_tests {
    use super::*;

    fn names_for(argv: &[&str], settings: &SettingsManager) -> Vec<String> {
        let args = crate::args::parse_args(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        custom_tools(
            &args,
            settings,
            std::path::Path::new("/w"),
            false,
            None,
            None,
        )
        .into_iter()
        .map(|t| t.name)
        .collect()
    }

    fn plugin_tools_in(names: &[String]) -> Vec<String> {
        names
            .iter()
            .filter(|n| hoocode_code_tools_optin::PLUGIN_TOOL_NAMES.contains(&n.as_str()))
            .cloned()
            .collect()
    }

    fn with_setting(enabled: bool) -> SettingsManager {
        let mut settings = SettingsManager::in_memory(Default::default());
        settings.set_enable_plugin_tools(enabled);
        settings
    }

    #[test]
    fn background_job_tools_are_registered_only_with_a_job_registry() {
        use hoocode_code_tool_bash::{
            JobRegistry, LocalBashOperations, SHELL_KILL_TOOL_NAME, SHELL_OUTPUT_TOOL_NAME,
        };
        let settings = SettingsManager::in_memory(Default::default());
        assert!(settings.enable_background_shell());
        let args = crate::args::parse_args(&[]);
        let cwd = std::path::Path::new("/w");
        let off: Vec<String> = custom_tools(&args, &settings, cwd, false, None, None)
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert!(!off.iter().any(|n| n == SHELL_OUTPUT_TOOL_NAME), "{off:?}");
        assert!(!off.iter().any(|n| n == SHELL_KILL_TOOL_NAME), "{off:?}");

        let jobs = JobRegistry::new("/unused/jobs", LocalBashOperations::new(None));
        let on: Vec<String> = custom_tools(&args, &settings, cwd, false, Some(&jobs), None)
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert!(on.iter().any(|n| n == SHELL_OUTPUT_TOOL_NAME), "{on:?}");
        assert!(on.iter().any(|n| n == SHELL_KILL_TOOL_NAME), "{on:?}");
    }

    #[test]
    fn plugin_tools_are_absent_by_default() {
        let names = names_for(&[], &SettingsManager::in_memory(Default::default()));
        assert!(plugin_tools_in(&names).is_empty(), "{names:?}");
    }

    #[test]
    fn plugin_tools_are_present_with_the_flag_or_the_setting() {
        let all: Vec<String> = hoocode_code_tools_optin::PLUGIN_TOOL_NAMES
            .iter()
            .map(|n| n.to_string())
            .collect();
        let by_flag = names_for(
            &["--enable-plugintools"],
            &SettingsManager::in_memory(Default::default()),
        );
        assert_eq!(plugin_tools_in(&by_flag), all);
        let by_setting = names_for(&[], &with_setting(true));
        assert_eq!(plugin_tools_in(&by_setting), all);
        assert!(plugin_tools_in(&names_for(&[], &with_setting(false))).is_empty());
    }

    #[test]
    fn a_subagent_child_never_gets_the_plugin_tools() {
        let names = names_for(
            &["--enable-plugintools", "--task-id", "t1"],
            &with_setting(true),
        );
        assert!(plugin_tools_in(&names).is_empty(), "{names:?}");
    }

    #[test]
    fn the_subagent_deny_list_names_the_same_tools() {
        assert_eq!(
            hoocode_code_subagents::pool::PLUGIN_TOOL_NAMES.to_vec(),
            hoocode_code_tools_optin::PLUGIN_TOOL_NAMES.to_vec()
        );
    }
}

#[cfg(test)]
mod approval_channel_tests {
    use super::{headless_approval_channel, ApprovalChannel, Mode};

    fn closed() -> ApprovalChannel {
        ApprovalChannel::Headless { fail_closed: true }
    }

    fn open() -> ApprovalChannel {
        ApprovalChannel::Headless { fail_closed: false }
    }

    #[test]
    fn rpc_fails_closed_unless_it_is_a_warm_worker() {
        assert_eq!(
            headless_approval_channel(Some(Mode::Rpc), false, false),
            closed()
        );
        // A warm worker with no fail-closed parent opts out for its own gate.
        assert_eq!(
            headless_approval_channel(Some(Mode::Rpc), true, false),
            open()
        );
        // A warm worker spawned by a fail-closed rpc parent stays closed.
        assert_eq!(
            headless_approval_channel(Some(Mode::Rpc), true, true),
            closed()
        );
    }

    #[test]
    fn print_and_json_allow_unless_inherited_from_a_fail_closed_rpc() {
        assert_eq!(headless_approval_channel(None, false, false), open());
        assert_eq!(
            headless_approval_channel(Some(Mode::Json), false, false),
            open()
        );
        // A json subagent of a fail-closed rpc parent (or a print run started
        // from one) fails closed too.
        assert_eq!(
            headless_approval_channel(Some(Mode::Json), false, true),
            closed()
        );
        assert_eq!(headless_approval_channel(None, false, true), closed());
    }
}

#[cfg(test)]
mod run_guard_tests {
    use super::{wrap_up_after, Content, GuardAction, RepeatCheck, TokenGuard};

    fn text(t: &str) -> Vec<Content> {
        vec![Content::Text(hoocode_ai_types::TextContent {
            text: t.to_string(),
            text_signature: None,
        })]
    }

    #[test]
    fn a_subagent_is_asked_to_wrap_up_at_80_percent_or_90_seconds_before() {
        let min = |m: u64| std::time::Duration::from_secs(m * 60);
        // 60-minute limit: 48 minutes in, 12 left.
        assert_eq!(wrap_up_after(60 * 60_000, true), min(48));
        // A short limit keeps the 90-second lead when 80% would be later.
        assert_eq!(
            wrap_up_after(5 * 60_000, true),
            std::time::Duration::from_secs(210)
        );
        assert_eq!(
            wrap_up_after(2 * 60_000, true),
            std::time::Duration::from_secs(30)
        );
        // A detached root run keeps the fixed lead.
        assert_eq!(
            wrap_up_after(240 * 60_000, false),
            min(240) - std::time::Duration::from_secs(90)
        );
        // A limit shorter than the lead asks at once.
        assert_eq!(wrap_up_after(30_000, true), std::time::Duration::ZERO);
    }

    #[test]
    fn the_same_call_with_the_same_result_three_times_is_a_repeat() {
        let mut check = RepeatCheck::default();
        let args = serde_json::json!({"command": "cargo test"});
        assert!(!check.record("Shell", &args, &text("1 failed")));
        assert!(!check.record("Read", &serde_json::json!({"path": "a"}), &text("x")));
        assert!(!check.record("Shell", &args, &text("1 failed")));
        assert!(check.record("Shell", &args, &text("1 failed")));
        assert_eq!(check.strikes, 1);
        // The window starts over after a strike.
        assert!(!check.record("Shell", &args, &text("1 failed")));
        assert!(!check.record("Shell", &args, &text("1 failed")));
        assert!(check.record("Shell", &args, &text("1 failed")));
        assert_eq!(check.strikes, 2);
    }

    #[test]
    fn a_retest_whose_output_changes_is_not_a_repeat() {
        let mut check = RepeatCheck::default();
        let args = serde_json::json!({"command": "cargo test"});
        for n in 0..10 {
            let out = format!("{n} failed");
            assert!(!check.record("Shell", &args, &text(&out)));
        }
        // Different arguments with the same output are different calls too.
        for n in 0..10 {
            let args = serde_json::json!({"path": format!("f{n}")});
            assert!(!check.record("Read", &args, &text("same")));
        }
        assert_eq!(check.strikes, 0);
    }

    #[test]
    fn polling_tools_and_calls_spread_past_the_window_are_not_repeats() {
        let mut check = RepeatCheck::default();
        let args = serde_json::json!({"id": "explore#1"});
        for _ in 0..20 {
            assert!(!check.record("AgentOutput", &args, &text("still running")));
        }
        let same = serde_json::json!({"path": "a"});
        for round in 0..5 {
            assert!(!check.record("Read", &same, &text("x")), "round {round}");
            for n in 0..5 {
                let other = serde_json::json!({"path": format!("o{round}{n}")});
                check.record("Read", &other, &text("y"));
            }
        }
        assert_eq!(check.strikes, 0);
    }

    /// Feed per-turn generated tokens to a guard with `limit`; one result per turn.
    fn token_turns(limit: u64, turns: &[u64]) -> Vec<Vec<GuardAction>> {
        let mut guard = TokenGuard::new(Some(limit));
        turns.iter().map(|t| guard.on_turn_end(*t)).collect()
    }

    fn steer(text: &str) -> GuardAction {
        GuardAction::Steer(text.to_string())
    }

    const WRAP_UP_1000: &str = "You have used 800 of your 1000-token limit for this task. Stop investigating or making changes now and write your final summary of findings and results in your next message.";
    const LIMIT_1000: &str = "You have reached your 1000-token limit for this task. Do not call any more tools. Reply now with your final summary of findings, results and anything left undone.";

    #[test]
    fn below_80_percent_nothing_is_sent() {
        let mut guard = TokenGuard::new(Some(1000));
        for used in [300, 300, 150] {
            assert!(guard.on_turn_end(used).is_empty());
        }
        assert!(!guard.reached);
        // No limit means no guard at all.
        let mut none = TokenGuard::new(None);
        for _ in 0..50 {
            assert!(none.on_turn_end(10_000).is_empty());
        }
        assert!(!none.reached);
    }

    #[test]
    fn crossing_80_percent_steers_once() {
        let turns = token_turns(1000, &[800, 50, 50, 50]);
        assert_eq!(turns[0], vec![steer(WRAP_UP_1000)]);
        assert!(turns[1..].iter().all(Vec::is_empty));
        assert!(token_turns(1000, &[700])[0].is_empty());
    }

    #[test]
    fn a_jump_from_77_to_129_percent_gets_the_limit_steer_then_an_abort_two_turns_later() {
        // 77% is below the wrap-up line; the next turn jumps to 129%.
        let turns = token_turns(1000, &[770, 520, 0, 0, 0]);
        assert!(turns[0].is_empty());
        assert_eq!(turns[1], vec![steer(LIMIT_1000)]);
        // The model sees the steer in the turn after next: that turn ends
        // the grace, and the abort lands at its start.
        assert!(turns[2].is_empty());
        assert_eq!(turns[3], vec![GuardAction::Abort]);
        assert!(turns[4].is_empty());
    }

    #[test]
    fn steered_at_88_percent_then_past_100_percent_gets_the_limit_steer_then_an_abort() {
        let turns = token_turns(1000, &[880, 175, 0, 0, 0]);
        assert_eq!(
            turns[0],
            vec![steer(
                "You have used 880 of your 1000-token limit for this task. Stop investigating or making changes now and write your final summary of findings and results in your next message."
            )]
        );
        assert_eq!(turns[1], vec![steer(LIMIT_1000)]);
        assert!(turns[2].is_empty());
        assert_eq!(turns[3], vec![GuardAction::Abort]);
        assert!(turns[4].is_empty());
    }

    #[test]
    fn the_abort_is_the_backstop_at_two_turns_after_the_crossing() {
        // The crossing turn is turn 0; nothing later than turn 2 is allowed.
        let mut guard = TokenGuard::new(Some(1000));
        assert_eq!(guard.on_turn_end(1000), vec![steer(LIMIT_1000)]);
        assert!(guard.on_turn_end(0).is_empty());
        assert_eq!(guard.on_turn_end(0), vec![GuardAction::Abort]);
        for _ in 0..5 {
            assert!(guard.on_turn_end(0).is_empty());
        }
        assert!(guard.reached);
    }

    #[test]
    fn no_second_80_percent_steer_while_under_the_limit() {
        let turns = token_turns(1000, &[800, 10, 90, 40]);
        assert_eq!(turns[0], vec![steer(WRAP_UP_1000)]);
        assert!(turns[1..].iter().all(Vec::is_empty));
    }

    #[test]
    fn the_repeat_check_is_quiet_while_the_token_limit_speaks() {
        let mut guard = TokenGuard::new(Some(1000));
        // The 80% steer turn speaks.
        let wrap_up = guard.on_turn_end(800);
        assert!(guard.speaks(&wrap_up));
        // A quiet turn below the limit does not.
        let quiet = guard.on_turn_end(50);
        assert!(!guard.speaks(&quiet));
        // The crossing turn speaks, and every grace turn after it, up to the abort.
        let crossing = guard.on_turn_end(200);
        assert!(guard.speaks(&crossing));
        for _ in 0..2 {
            let grace = guard.on_turn_end(0);
            assert!(guard.speaks(&grace));
        }
        // A run that never reaches 80% is never speaking.
        let fresh = TokenGuard::new(Some(1000));
        assert!(!fresh.speaks(&[]));
    }

    #[test]
    fn a_run_that_ends_during_grace_is_never_aborted_and_stays_flagged() {
        // The run ends after the crossing turn: the caller stops calling
        // `on_turn_end`. The flag was set at the crossing, so the result is
        // Partial with the run's own final text.
        let mut guard = TokenGuard::new(Some(1000));
        assert_eq!(guard.on_turn_end(1200), vec![steer(LIMIT_1000)]);
        assert!(guard.reached);
    }
}

#[cfg(test)]
mod image_tool_tests {
    use super::{image_tool_wanted, is_chat_entry, Args, ScopedEntry};
    use hoocode_code_settings::ImageUse;

    fn args(argv: &[&str]) -> Args {
        crate::args::parse_args(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    fn entry(model: &str, image: Option<ImageUse>) -> ScopedEntry {
        ScopedEntry {
            model: model.into(),
            effort: None,
            category: None,
            alias: None,
            image,
            video: None,
        }
    }

    #[test]
    fn the_image_tool_is_registered_only_in_tui_rpc_and_app_server() {
        assert!(image_tool_wanted(
            &args(&["--mode", "rpc"]),
            false,
            false,
            false
        ));
        assert!(image_tool_wanted(&args(&[]), true, false, false));
        assert!(image_tool_wanted(&args(&[]), false, true, false));
        assert!(!image_tool_wanted(
            &args(&["-p", "start"]),
            false,
            false,
            false
        ));
        assert!(!image_tool_wanted(
            &args(&["--mode", "json"]),
            false,
            false,
            false
        ));
        // Light preset, and a subagent child (a task id) of an rpc run.
        assert!(!image_tool_wanted(
            &args(&["--mode", "rpc"]),
            false,
            false,
            true
        ));
        assert!(!image_tool_wanted(
            &args(&["--mode", "rpc", "--task-id", "t1"]),
            false,
            false,
            false
        ));
    }

    /// `image: only` is not part of the chat scope; `also` and a plain entry are.
    #[test]
    fn an_only_entry_is_not_a_chat_entry() {
        assert!(!is_chat_entry(&entry("a/b", Some(ImageUse::Only))));
        assert!(is_chat_entry(&entry("a/b", Some(ImageUse::Also))));
        assert!(is_chat_entry(&entry("a/b", None)));
    }
}
