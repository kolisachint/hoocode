//! `AgentSession`: the agent lifecycle shared by the hoocode run modes.
//!
//! It covers the session core, session statistics and services, building a
//! session, retry, compaction, tree navigation, the runtime, and the session
//! working directory.

pub use hoocode_code_auth::auth_guidance;
pub mod auto_name;
pub mod compaction;
pub mod event_bus;
pub mod exec;
pub mod format;
pub mod hooks;
pub mod mcp;
pub mod mcp_rows;
pub mod model_fallback;
mod output_cap;
pub mod output_guard;
pub mod parked;
pub mod plugin_source;
pub mod provider_health;
pub mod resources;
pub mod retry;
pub mod runtime;
pub mod services;
pub mod session;
pub mod stats;
pub mod tree;

pub use auto_name::{parse_name_reply, pick_naming_model, AutoNameMode};
pub use compaction::{CompactionPlan, CompactionReason};
pub use hoocode_agent_types::JOB_WAKE_MESSAGE;
pub use hooks::{
    CommandFuture, ExpandedInput, ExtensionCommandInfo, ExtensionError, ExtensionHooks,
    ExtensionSummary, ExtensionUiRequest, ForkPosition, NoExtensions, NotifyLevel, ResourceLoader,
    SessionEvent, SessionEventFuture, SessionEventResult, SessionShutdownReason, SessionStartEvent,
    SessionStartReason, SessionSwitchReason, SlashCommandInfo, StaticResourceLoader, TemplateKind,
    TreePreparation,
};
pub use parked::{file_sha256, ParkedCall, ParkedDecision, ParkedOutcome};
pub use plugin_source::PluginSource;
pub use resources::DefaultResources;
pub use runtime::{
    create_agent_session_runtime, AgentSessionRuntime, ChangeDirectoryResult, CreatedRuntime,
    ForkResult, NewSessionRequest, ReplaceResult, RuntimeError, RuntimeFactory, RuntimeRequest,
};
pub use services::{
    create_agent_session, create_agent_session_services, default_base_tools,
    AgentSessionRuntimeDiagnostic, AgentSessionServices, CreateAgentSessionOptions,
    CreatedAgentSession, DiagnosticKind, NoTools,
};
pub use session::{
    compaction_result_json, AgentSession, AgentSessionConfig, AgentSessionError, AgentSessionEvent,
    BaseTools, BaseToolsContext, BaseToolsFactory, CycleDirection, DeliverAs, InputSource,
    ModelCycleResult, PreflightResult, PromptOptions, ScopedModel, SessionSubscription,
    StreamingBehavior, ToolInfo, ToolSource, DEFAULT_ACTIVE_TOOL_NAMES, DEFAULT_THINKING_LEVEL,
};
pub use stats::{
    AssistantUsageTotals, ContextUsage, ForkableMessage, SessionStats, TokenStats,
    TranscriptSelection,
};
pub use tree::{NavigateTreeOptions, NavigateTreeResult};
