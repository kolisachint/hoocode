//! Method names, request params and results, notifications and server
//! requests. Incoming params ignore fields we don't use: real clients send
//! many more.

use crate::jsonrpc::RequestId;
use crate::types::{
    SandboxPolicy, Subagent, Thread, ThreadItem, ThreadStatus, Turn, TurnError, TurnPlanStep,
    UserInput,
};
use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Wire method names.
pub mod methods {
    pub const INITIALIZE: &str = "initialize";
    pub const INITIALIZED: &str = "initialized";
    pub const THREAD_START: &str = "thread/start";
    pub const THREAD_RESUME: &str = "thread/resume";
    pub const THREAD_LIST: &str = "thread/list";
    pub const THREAD_READ: &str = "thread/read";
    pub const THREAD_UNSUBSCRIBE: &str = "thread/unsubscribe";
    pub const TURN_START: &str = "turn/start";
    pub const TURN_STEER: &str = "turn/steer";
    pub const TURN_INTERRUPT: &str = "turn/interrupt";
    pub const ACCOUNT_READ: &str = "account/read";
    pub const MODEL_LIST: &str = "model/list";
    pub const CONFIG_REQUIREMENTS_READ: &str = "configRequirements/read";
    pub const SKILLS_LIST: &str = "skills/list";
    pub const THREAD_LOADED_LIST: &str = "thread/loaded/list";

    pub const THREAD_STARTED: &str = "thread/started";
    pub const THREAD_STATUS_CHANGED: &str = "thread/status/changed";
    pub const TURN_STARTED: &str = "turn/started";
    pub const TURN_COMPLETED: &str = "turn/completed";
    pub const ITEM_STARTED: &str = "item/started";
    pub const ITEM_COMPLETED: &str = "item/completed";
    pub const AGENT_MESSAGE_DELTA: &str = "item/agentMessage/delta";
    /// The turn's plan changed (hoocode's `TodoWrite`): the whole list each time.
    pub const TURN_PLAN_UPDATED: &str = "turn/plan/updated";
    /// The turn's subagents changed: the whole list each time (hoocode's own message).
    pub const TURN_SUBAGENTS_UPDATED: &str = "turn/subagents/updated";
    pub const SERVER_REQUEST_RESOLVED: &str = "serverRequest/resolved";
    pub const ERROR: &str = "error";

    pub const COMMAND_EXECUTION_REQUEST_APPROVAL: &str = "item/commandExecution/requestApproval";
    pub const FILE_CHANGE_REQUEST_APPROVAL: &str = "item/fileChange/requestApproval";
    /// Server request: run one of the client's own tools (`dynamicTools`).
    pub const DYNAMIC_TOOL_CALL: &str = "item/tool/call";
    /// Server request: put the model's `AskUserQuestion` questions to the user.
    pub const TOOL_REQUEST_USER_INPUT: &str = "item/tool/requestUserInput";
}

// ---------------------------------------------------------------------------
// initialize

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeCapabilities {
    #[serde(default)]
    pub experimental_api: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opt_out_notification_methods: Option<Vec<String>>,
    /// hoocode's addition: the client answers `item/tool/requestUserInput`. Without it the model's
    /// `AskUserQuestion` is told there is no UI.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub request_user_input: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub client_info: ClientInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<InitializeCapabilities>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    pub user_agent: String,
    pub codex_home: String,
    pub platform_family: String,
    pub platform_os: String,
}

// ---------------------------------------------------------------------------
// thread/*

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStartParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
    /// Not used yet: the built-in system prompt stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_instructions: Option<String>,
    /// Standing instructions for the thread, added to its system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
    /// Reasoning effort (`off` … `max`) for the new thread. Must be one the
    /// model supports; without it the scoped model's own effort applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Tools the client runs itself. The model sees them like any other tool; a call reaches the
    /// client as an `item/tool/call` request and the turn waits for its answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_tools: Option<Vec<DynamicToolSpec>>,
    /// `untrusted`, `on-request` (the default) or `never`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<Value>,
    /// `read-only`, `workspace-write` or `danger-full-access` (the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadResumeParams {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort, as on `thread/start`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The client's tools, as on `thread/start`. When given, they replace the thread's client
    /// tools (an empty list removes them); when absent, the thread keeps the ones it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_tools: Option<Vec<DynamicToolSpec>>,
    /// `untrusted`, `on-request` (the default) or `never`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<Value>,
    /// `read-only`, `workspace-write` or `danger-full-access` (the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    /// The thread's standing instructions, as on `thread/start`. When given, they replace the
    /// thread's (blank text removes them); when absent, the thread keeps the ones it has. A
    /// thread opened from disk has none until a resume gives them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
}

/// A tool the client registers on a thread and runs itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicToolSpec {
    /// Letters, digits, `_` and `-`, starting with a letter, at most 64 characters.
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// JSON Schema for the arguments.
    pub input_schema: Value,
}

/// The result of `thread/start` and `thread/resume`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSessionResponse {
    pub thread: Thread,
    pub model: String,
    pub model_provider: String,
    #[serde(default)]
    pub service_tier: Option<String>,
    pub cwd: String,
    #[serde(default)]
    pub instruction_sources: Vec<String>,
    pub approval_policy: String,
    pub approvals_reviewer: String,
    pub sandbox: SandboxPolicy,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListResponse {
    pub data: Vec<Thread>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadReadParams {
    pub thread_id: String,
    #[serde(default)]
    pub include_turns: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadReadResponse {
    pub thread: Thread,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadUnsubscribeParams {
    pub thread_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadUnsubscribeStatus {
    NotLoaded,
    NotSubscribed,
    Unsubscribed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadUnsubscribeResponse {
    pub status: ThreadUnsubscribeStatus,
}

// ---------------------------------------------------------------------------
// turn/*

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStartParams {
    pub thread_id: String,
    pub input: Vec<UserInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort for this turn and the ones after it. Applied after
    /// `model`; must be a level the (new) model supports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnStartResponse {
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSteerParams {
    pub thread_id: String,
    pub input: Vec<UserInput>,
    pub expected_turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSteerResponse {
    pub turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnInterruptParams {
    pub thread_id: String,
    pub turn_id: String,
}

/// Serializes to `{}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnInterruptResponse {}

// ---------------------------------------------------------------------------
// Neutral results for clients that probe at startup.

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAccountResponse {
    #[serde(default)]
    pub account: Option<Value>,
    pub requires_openai_auth: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningEffortOption {
    pub reasoning_effort: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub model: String,
    pub display_name: String,
    pub description: String,
    pub hidden: bool,
    pub is_default: bool,
    pub default_reasoning_effort: String,
    pub supported_reasoning_efforts: Vec<ReasoningEffortOption>,
    #[serde(default)]
    pub input_modalities: Vec<String>,
    /// The scoped entry's `category` (`cheap`, `fast`, `standard`, `capable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The scoped entry's `alias`; a client may name the model by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

/// `model/list`. Hidden models (outside the user's model scope) are left out
/// unless `includeHidden`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelListParams {
    #[serde(default)]
    pub include_hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelListResponse {
    pub data: Vec<ModelInfo>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigRequirementsReadResponse {
    #[serde(default)]
    pub requirements: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillsListParams {
    #[serde(default)]
    pub cwds: Vec<String>,
}

/// Skills for one folder. hoocode's skills are not exposed yet: always empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillsListEntry {
    pub cwd: String,
    pub skills: Vec<Value>,
    pub errors: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillsListResponse {
    pub data: Vec<SkillsListEntry>,
}

/// Ids of the threads loaded in memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLoadedListResponse {
    pub data: Vec<String>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Notifications

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadStartedNotification {
    pub thread: Thread,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStatusChangedNotification {
    pub thread_id: String,
    pub status: ThreadStatus,
    /// [`crate::RunState`] of `status` and the last turn; hoocode's field, always sent.
    #[serde(default)]
    pub state: Option<crate::RunState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStartedNotification {
    pub thread_id: String,
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCompletedNotification {
    pub thread_id: String,
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemStartedNotification {
    pub item: ThreadItem,
    pub thread_id: String,
    pub turn_id: String,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemCompletedNotification {
    pub item: ThreadItem,
    pub thread_id: String,
    pub turn_id: String,
    pub completed_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessageDeltaNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub delta: String,
}

/// `turn/plan/updated`: the whole plan, sent after each successful `TodoWrite` and replayed to a
/// client that resumes the thread during the turn. `explanation` is always `null` (TodoWrite has
/// none).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPlanUpdatedNotification {
    pub thread_id: String,
    pub turn_id: String,
    #[serde(default)]
    pub explanation: Option<String>,
    pub plan: Vec<TurnPlanStep>,
}

/// `turn/subagents/updated`, ours: every subagent the turn has started, at every depth, in the
/// order they started.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSubagentsUpdatedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub subagents: Vec<Subagent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRequestResolvedNotification {
    pub thread_id: String,
    pub request_id: RequestId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorNotification {
    pub error: TurnError,
    pub will_retry: bool,
    pub thread_id: String,
    pub turn_id: String,
}

// ---------------------------------------------------------------------------
// Server requests (approvals)

/// The subagent an approval request comes from (`subagent`, ours). Absent when the thread's own
/// agent asks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskingSubagent {
    /// The run that asks: its `id` in `turn/subagents/updated`.
    pub id: String,
    /// The agent's name, such as `explore`.
    pub name: String,
    /// The agents from the thread's own down to the one that asks, the last included.
    pub path: Vec<String>,
    /// What it works on, in the words of the agent that started it.
    #[serde(default)]
    pub task: Option<String>,
    /// 1 for a subagent of the thread's own agent.
    pub depth: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecutionRequestApprovalParams {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The subagent that asks. `itemId` is then the thread's own `Agent` call that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<AskingSubagent>,
    /// The web page a browser call acts on, as its agent last saw it (ours).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChangeRequestApprovalParams {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_root: Option<String>,
    /// The subagent that asks. `itemId` is then the thread's own `Agent` call that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<AskingSubagent>,
}

/// The answer to an approval request. Amendment variants (objects such as
/// `{"acceptWithExecpolicyAmendment": …}`) all become `AcceptWithAmendment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Accept,
    AcceptForSession,
    AcceptWithAmendment,
    Decline,
    Cancel,
}

impl Serialize for ApprovalDecision {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(match self {
            // Never sent by us; `accept` is the closest plain decision.
            ApprovalDecision::Accept | ApprovalDecision::AcceptWithAmendment => "accept",
            ApprovalDecision::AcceptForSession => "acceptForSession",
            ApprovalDecision::Decline => "decline",
            ApprovalDecision::Cancel => "cancel",
        })
    }
}

impl<'de> Deserialize<'de> for ApprovalDecision {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Value::deserialize(d)? {
            Value::String(s) => match s.as_str() {
                "accept" => Ok(ApprovalDecision::Accept),
                "acceptForSession" => Ok(ApprovalDecision::AcceptForSession),
                "decline" => Ok(ApprovalDecision::Decline),
                "cancel" => Ok(ApprovalDecision::Cancel),
                other => Err(serde::de::Error::custom(format!(
                    "unknown approval decision `{other}`"
                ))),
            },
            Value::Object(_) => Ok(ApprovalDecision::AcceptWithAmendment),
            _ => Err(serde::de::Error::custom("invalid approval decision")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalResponse {
    pub decision: ApprovalDecision,
}

// ---------------------------------------------------------------------------
// Server requests (client tools)

/// `item/tool/call`: the model called one of the client's `dynamicTools`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicToolCallParams {
    pub thread_id: String,
    pub turn_id: String,
    pub call_id: String,
    /// Always `null` from hoocode; sent because the field is required on the wire.
    pub namespace: Option<String>,
    pub tool: String,
    pub arguments: Value,
}

/// The client's answer to `item/tool/call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicToolCallResponse {
    #[serde(default)]
    pub content_items: Vec<DynamicToolContentItem>,
    pub success: bool,
}

// ---------------------------------------------------------------------------
// Server requests (questions)

/// `item/tool/requestUserInput`: the model asks the user one or more questions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolRequestUserInputParams {
    pub thread_id: String,
    pub turn_id: String,
    /// The `AskUserQuestion` call's id.
    pub item_id: String,
    pub questions: Vec<UserInputQuestion>,
    /// Always `true`: the turn waits for the answer.
    pub is_blocking: bool,
    /// Always `null`: hoocode never answers for the user.
    pub auto_resolution_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputQuestion {
    /// The key of this question's answer (`q0`, `q1`, …).
    pub id: String,
    /// A short label for the question.
    pub header: String,
    pub question: String,
    /// The user may type their own answer.
    pub is_other: bool,
    pub is_secret: bool,
    pub options: Option<Vec<UserInputOption>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
    /// hoocode's addition: the model's suggested pick. Written only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
}

/// The answer to `item/tool/requestUserInput`: question id → the chosen label or typed text. An
/// empty `answers` map means the user skipped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolRequestUserInputResponse {
    #[serde(default)]
    pub answers: std::collections::BTreeMap<String, UserInputAnswer>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserInputAnswer {
    #[serde(default)]
    pub answers: Vec<String>,
}

/// One piece of a client tool's result. Kinds hoocode doesn't know parse as `Unknown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DynamicToolContentItem {
    InputText {
        text: String,
    },
    /// A `data:` URL; other URLs are passed to the model as text.
    InputImage {
        image_url: String,
    },
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn initialize_ignores_unknown_fields() {
        let p: InitializeParams = serde_json::from_value(json!({
            "clientInfo": {"name":"codex-tui","title":null,"version":"0.159.3"},
            "capabilities": {"experimentalApi": true, "requestAttestation": false}
        }))
        .unwrap();
        assert_eq!(p.client_info.name, "codex-tui");
        assert!(p.capabilities.unwrap().experimental_api);
        let r = InitializeResponse {
            user_agent: "hoocode/0.1.1".into(),
            codex_home: "/h".into(),
            platform_family: "unix".into(),
            platform_os: "macos".into(),
        };
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            json!({"userAgent":"hoocode/0.1.1","codexHome":"/h","platformFamily":"unix","platformOs":"macos"})
        );
    }

    #[test]
    fn thread_start_accepts_empty_and_full_params() {
        let p: ThreadStartParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(p, ThreadStartParams::default());
        let p: ThreadStartParams = serde_json::from_value(json!({
            "model":"m","cwd":"/w","approvalPolicy":"on-request","sandbox":"workspace-write",
            "config":{"hoocode.profile":"reviewer"},"experimentalRawEvents":false
        }))
        .unwrap();
        assert_eq!(p.model.as_deref(), Some("m"));
        assert_eq!(p.config.unwrap()["hoocode.profile"], json!("reviewer"));
    }

    #[test]
    fn required_nullable_fields_are_sent() {
        let r = ThreadListResponse {
            data: vec![],
            next_cursor: None,
            backwards_cursor: None,
        };
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            json!({"data":[],"nextCursor":null,"backwardsCursor":null})
        );
        assert_eq!(
            serde_json::to_value(TurnInterruptResponse {}).unwrap(),
            json!({})
        );
    }

    #[test]
    fn approval_decisions_parse_leniently() {
        let d = |v: Value| serde_json::from_value::<ApprovalResponse>(json!({"decision": v}));
        assert_eq!(
            d(json!("accept")).unwrap().decision,
            ApprovalDecision::Accept
        );
        assert_eq!(
            d(json!("acceptForSession")).unwrap().decision,
            ApprovalDecision::AcceptForSession
        );
        assert_eq!(
            d(json!("decline")).unwrap().decision,
            ApprovalDecision::Decline
        );
        assert_eq!(
            d(json!("cancel")).unwrap().decision,
            ApprovalDecision::Cancel
        );
        assert_eq!(
            d(json!({"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["ls"]}}))
                .unwrap()
                .decision,
            ApprovalDecision::AcceptWithAmendment
        );
        assert!(d(json!("maybe")).is_err());
        assert!(d(json!(3)).is_err());
    }

    #[test]
    fn dynamic_tools_parse_on_thread_start() {
        let p: ThreadStartParams = serde_json::from_value(json!({
            "dynamicTools":[{"type":"function","name":"task_start","description":"Start a task",
                "inputSchema":{"type":"object"}}]
        }))
        .unwrap();
        let tools = p.dynamic_tools.unwrap();
        assert_eq!(tools[0].name, "task_start");
        assert_eq!(tools[0].input_schema, json!({"type":"object"}));
        let r: ThreadResumeParams = serde_json::from_value(json!({"threadId":"t"})).unwrap();
        assert!(r.dynamic_tools.is_none());
    }

    #[test]
    fn dynamic_tool_call_shapes() {
        let p = DynamicToolCallParams {
            thread_id: "t".into(),
            turn_id: "u".into(),
            call_id: "c".into(),
            namespace: None,
            tool: "task_start".into(),
            arguments: json!({"title":"x"}),
        };
        assert_eq!(
            serde_json::to_value(p).unwrap(),
            json!({"threadId":"t","turnId":"u","callId":"c","namespace":null,"tool":"task_start","arguments":{"title":"x"}})
        );
        let r: DynamicToolCallResponse = serde_json::from_value(json!({
            "contentItems":[{"type":"inputText","text":"ok"},{"type":"inputImage","imageUrl":"data:image/png;base64,AA=="},{"type":"inputAudio","audioUrl":"x"}],
            "success":true
        }))
        .unwrap();
        assert!(r.success);
        assert_eq!(
            r.content_items,
            vec![
                DynamicToolContentItem::InputText { text: "ok".into() },
                DynamicToolContentItem::InputImage {
                    image_url: "data:image/png;base64,AA==".into()
                },
                DynamicToolContentItem::Unknown,
            ]
        );
    }

    #[test]
    fn user_input_request_shapes() {
        let p = ToolRequestUserInputParams {
            thread_id: "t".into(),
            turn_id: "u".into(),
            item_id: "c".into(),
            questions: vec![UserInputQuestion {
                id: "q0".into(),
                header: "Database".into(),
                question: "Which database?".into(),
                is_other: true,
                is_secret: false,
                options: Some(vec![
                    UserInputOption {
                        label: "Postgres".into(),
                        description: "".into(),
                        recommended: true,
                    },
                    UserInputOption {
                        label: "SQLite".into(),
                        description: "small".into(),
                        recommended: false,
                    },
                ]),
            }],
            is_blocking: true,
            auto_resolution_ms: None,
        };
        assert_eq!(
            serde_json::to_value(p).unwrap(),
            json!({"threadId":"t","turnId":"u","itemId":"c","isBlocking":true,"autoResolutionMs":null,
                "questions":[{"id":"q0","header":"Database","question":"Which database?","isOther":true,
                    "isSecret":false,"options":[{"label":"Postgres","description":"","recommended":true},
                    {"label":"SQLite","description":"small"}]}]})
        );
        let r: ToolRequestUserInputResponse =
            serde_json::from_value(json!({"answers":{"q0":{"answers":["SQLite"]}}})).unwrap();
        assert_eq!(r.answers["q0"].answers, vec!["SQLite".to_string()]);
        let empty: ToolRequestUserInputResponse = serde_json::from_value(json!({})).unwrap();
        assert!(empty.answers.is_empty());
    }

    #[test]
    fn approval_request_params_shape() {
        let p = CommandExecutionRequestApprovalParams {
            thread_id: "t".into(),
            turn_id: "u".into(),
            item_id: "i".into(),
            started_at_ms: 5,
            command: Some("ls".into()),
            cwd: Some("/w".into()),
            reason: None,
            subagent: None,
            page: None,
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            json!({"threadId":"t","turnId":"u","itemId":"i","startedAtMs":5,"command":"ls","cwd":"/w"})
        );
        let relayed = CommandExecutionRequestApprovalParams {
            subagent: Some(AskingSubagent {
                id: "r2".into(),
                name: "explore".into(),
                path: vec!["general-purpose".into(), "explore".into()],
                task: Some("Read the bills".into()),
                depth: 2,
            }),
            page: Some("https://a.test/".into()),
            ..p
        };
        let value = serde_json::to_value(relayed).unwrap();
        assert_eq!(
            value["subagent"],
            json!({"id":"r2","name":"explore","path":["general-purpose","explore"],
                   "task":"Read the bills","depth":2})
        );
        assert_eq!(value["page"], "https://a.test/");
    }

    #[test]
    fn a_plan_update_carries_every_step_and_a_null_explanation() {
        let n = TurnPlanUpdatedNotification {
            thread_id: "t".into(),
            turn_id: "u".into(),
            explanation: None,
            plan: vec![
                crate::TurnPlanStep {
                    step: "Read the spec".into(),
                    status: crate::TurnPlanStepStatus::Completed,
                },
                crate::TurnPlanStep {
                    step: "Write the code".into(),
                    status: crate::TurnPlanStepStatus::InProgress,
                },
                crate::TurnPlanStep {
                    step: "Open the PR".into(),
                    status: crate::TurnPlanStepStatus::Pending,
                },
            ],
        };
        assert_eq!(
            serde_json::to_value(&n).unwrap(),
            json!({"threadId": "t", "turnId": "u", "explanation": null, "plan": [
                {"step": "Read the spec", "status": "completed"},
                {"step": "Write the code", "status": "inProgress"},
                {"step": "Open the PR", "status": "pending"}
            ]})
        );
        assert_eq!(methods::TURN_PLAN_UPDATED, "turn/plan/updated");
    }

    #[test]
    fn a_result_file_item_has_a_path_a_kind_and_a_title() {
        let item = ThreadItem::ResultFile {
            id: "f".into(),
            path: "/w/notes.md".into(),
            kind: crate::ResultFileKind::Markdown,
            title: "Notes".into(),
        };
        let v = serde_json::to_value(&item).unwrap();
        assert_eq!(
            v,
            json!({"type": "resultFile", "id": "f", "path": "/w/notes.md", "kind": "markdown", "title": "Notes"})
        );
        assert_eq!(serde_json::from_value::<ThreadItem>(v).unwrap(), item);
        assert_eq!(item.id(), "f");
    }
}
