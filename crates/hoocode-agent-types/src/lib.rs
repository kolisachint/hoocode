//! Shared types for hoocode agents.
//!
//! Used by the agent runtime, harness, and tool crates.

use hoocode_ai_types::{
    AssistantMessage, AssistantMessageEvent, Content, Message, Model, SimpleStreamOptions,
    ThinkingLevel, ToolResultMessage, UserContent, UserMessage,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

pub mod injected;
pub use injected::{
    final_message, injected_summary, is_injected_message, parse_background_result,
    parse_fallback_header, BackgroundVerdict, ALREADY_READ, JOB_WAKE_MESSAGE,
};
pub mod tool_origin;
pub use tool_origin::{
    browser_call_subject, collision_notices, current_tool_name, same_tool, shell_is_read_only,
    upgrade_allow_list, valid_plugin_tool_name, Collision, ToolOrigin, ToolSelector,
    ToolSelectorError, BROWSER_HELPER, READ_ONLY_SHELL,
};

// ---------------------------------------------------------------------------
// Tool execution mode
// ---------------------------------------------------------------------------

/// How tool calls from a single assistant message are executed.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum ToolExecutionMode {
    Sequential,
    #[default]
    Parallel,
}

// ---------------------------------------------------------------------------
// Agent tool call
// ---------------------------------------------------------------------------

/// A single tool call content block emitted by an assistant message.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentToolCall {
    pub id: String,
    /// The model-facing name.
    pub name: String,
    pub arguments: serde_json::Value,
    /// Where the called tool comes from. The loop takes it from the tool the name finds in the
    /// session's registry; a name the session does not have is `BuiltIn` (such a call never runs).
    /// Gates and the harness read it here, never from the name.
    pub origin: ToolOrigin,
}

// ---------------------------------------------------------------------------
// Permission gate
// ---------------------------------------------------------------------------

/// Decision returned by a permission gate for a requested tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Approve this invocation.
    Grant,
    /// Approve this invocation and all future invocations of this tool.
    GrantAlways,
    /// Reject this invocation.
    Deny { reason: String },
}

/// A gate that approves or denies tool calls before they are executed.
///
/// Implementations may prompt the user, consult a configuration policy, or
/// auto-approve based on the tool name and arguments.
pub trait PermissionGate: Send + Sync {
    /// Return the permission decision for `tool_call`.
    fn request(&self, tool_call: &AgentToolCall) -> PermissionDecision;

    /// The decision for a request a running tool makes for itself (a plugin's network
    /// request), not the agent loop's per-call check. Such a request never parks a detached
    /// run: a gate that can park overrides this to deny instead. Defaults to [`request`](Self::request).
    fn request_in_tool(&self, tool_call: &AgentToolCall) -> PermissionDecision {
        self.request(tool_call)
    }
}

/// A finished background tool result.
#[derive(Debug, Clone)]
pub struct BackgroundToolResult {
    pub tool_call: AgentToolCall,
    pub result: AgentToolResult,
    pub is_error: bool,
}

// ---------------------------------------------------------------------------
// Tool lifecycle hooks
// ---------------------------------------------------------------------------

/// Context passed to `before_tool_call`. `args` are the validated arguments
/// the tool will run with; the hook may change them in place (as the
/// TypeScript hook mutates its `args` object).
#[derive(Debug, Clone)]
pub struct BeforeToolCallContext {
    pub assistant_message: AssistantMessage,
    pub tool_call: AgentToolCall,
    pub args: serde_json::Value,
    pub context: AgentContext,
}

/// Result from `before_tool_call`.
#[derive(Debug, Clone)]
pub struct BeforeToolCallResult {
    pub block: bool,
    pub reason: Option<String>,
}

/// Context passed to `after_tool_call`.
#[derive(Debug, Clone)]
pub struct AfterToolCallContext {
    pub assistant_message: AssistantMessage,
    pub tool_call: AgentToolCall,
    pub args: serde_json::Value,
    pub result: AgentToolResult,
    pub is_error: bool,
    pub context: AgentContext,
}

/// Partial override returned from `after_tool_call`.
#[derive(Debug, Clone, Default)]
pub struct AfterToolCallResult {
    pub content: Option<Vec<Content>>,
    pub details: Option<serde_json::Value>,
    pub is_error: Option<bool>,
    pub terminate: Option<bool>,
}

// ---------------------------------------------------------------------------
// Agent events
// ---------------------------------------------------------------------------

/// Lifecycle events emitted by the agent loop.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    AgentStart,
    TurnStart,
    MessageStart {
        message: AgentMessage,
    },
    /// A streaming update of the assistant message; carries the provider event.
    MessageUpdate {
        /// The provider event, shared by every listener and queue. Its `partial`
        /// is empty (listeners that kept it would force the provider to copy the
        /// message on its next write); the message so far is `message`.
        assistant_message_event: Arc<AssistantMessageEvent>,
        message: Arc<AgentMessage>,
    },
    MessageEnd {
        message: AgentMessage,
    },
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        args: serde_json::Value,
        /// The tool's origin; `None` when the call names no tool the session has.
        origin: Option<ToolOrigin>,
        /// The tool's renderer hint from its plugin, for the TUI; `None` when it has none.
        render: Option<String>,
    },
    /// A partial result streamed by a running tool (`onUpdate`).
    ToolExecutionUpdate {
        tool_call_id: String,
        tool_name: String,
        args: serde_json::Value,
        partial_result: AgentToolResult,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        result: AgentToolResult,
        is_error: bool,
    },
    TurnEnd {
        message: AssistantMessage,
        tool_results: Vec<ToolResultMessage>,
    },
    AgentEnd {
        messages: Vec<AgentMessage>,
    },
}

impl AgentEvent {
    /// The event as hoocode's `--mode json` / RPC stream prints it
    /// (`JSON.stringify` of the TS `AgentEvent`, keys in agent-loop.ts order).
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::{json, Value};
        match self {
            AgentEvent::AgentStart => json!({"type": "agent_start"}),
            AgentEvent::TurnStart => json!({"type": "turn_start"}),
            AgentEvent::MessageStart { message } => {
                json!({"type": "message_start", "message": json_value(message)})
            }
            AgentEvent::MessageUpdate {
                assistant_message_event,
                message,
            } => json!({
                "type": "message_update",
                "assistantMessageEvent": match message.as_ref() {
                    AgentMessage::Assistant(partial) => {
                        assistant_message_event.to_json_with(Some(partial))
                    }
                    _ => assistant_message_event.to_json(),
                },
                "message": json_value(message),
            }),
            AgentEvent::MessageEnd { message } => {
                json!({"type": "message_end", "message": json_value(message)})
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
                origin,
                render,
            } => {
                let mut event = json!({
                    "type": "tool_execution_start",
                    "toolCallId": tool_call_id,
                    "toolName": tool_name,
                    "origin": origin,
                    "args": args,
                });
                // Only a plugin tool with a hint carries one; built-in events are unchanged.
                if let Some(render) = render {
                    event["render"] = json!(render);
                }
                event
            }
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                args,
                partial_result,
            } => json!({
                "type": "tool_execution_update",
                "toolCallId": tool_call_id,
                "toolName": tool_name,
                "args": args,
                "partialResult": partial_result.to_json(),
            }),
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
            } => json!({
                "type": "tool_execution_end",
                "toolCallId": tool_call_id,
                "toolName": tool_name,
                "result": result.to_json(),
                "isError": is_error,
            }),
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => json!({
                "type": "turn_end",
                "message": hoocode_ai_types::assistant_message_json(message),
                "toolResults": tool_results
                    .iter()
                    .map(tool_result_json)
                    .collect::<Vec<Value>>(),
            }),
            AgentEvent::AgentEnd { messages } => json!({
                "type": "agent_end",
                "messages": messages.iter().map(json_value).collect::<Vec<Value>>(),
            }),
        }
    }
}

/// `serde_json::to_value` for types that always serialize (messages, content).
fn json_value<T: Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// A tool result message as it appears on the wire, `"role":"toolResult"` first.
fn tool_result_json(message: &ToolResultMessage) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("role".into(), "toolResult".into());
    if let serde_json::Value::Object(fields) = json_value(message) {
        map.extend(fields);
    }
    serde_json::Value::Object(map)
}

// ---------------------------------------------------------------------------
// Agent message (hoocode `AgentMessage` union, tagged by `role`)
// ---------------------------------------------------------------------------
//
// Mirrors `AgentMessage` in hoocode `packages/agent/src/types.ts` plus the harness
// roles declared in `packages/agent/src/harness/messages.ts`. Serialized exactly as
// in hoocode session files: `{"role":"user",...}`, `{"role":"bashExecution",...}`.

/// `!` / `!!` bash execution recorded in the conversation (`role: "bashExecution"`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashExecutionMessage {
    pub command: String,
    pub output: String,
    /// `undefined` in TS when the process did not exit normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    pub cancelled: bool,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
    pub timestamp: i64,
    /// `!!` prefix: excluded from LLM context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_from_context: Option<bool>,
}

/// Extension-injected message (`role: "custom"`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomMessage {
    pub custom_type: String,
    pub content: UserContent,
    pub display: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    pub timestamp: i64,
}

/// Summary of an abandoned branch (`role: "branchSummary"`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSummaryMessage {
    pub summary: String,
    pub from_id: String,
    pub timestamp: i64,
}

/// Compaction summary (`role: "compactionSummary"`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionSummaryMessage {
    pub summary: String,
    pub tokens_before: u64,
    /// Absent on entries written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_after: Option<u64>,
    pub timestamp: i64,
    /// The missions folded into this summary (`M1–M3`), for the Mission
    /// Control JETTISONED row. Absent on entries written before compaction
    /// knew the transcript's missions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_range: Option<(usize, usize)>,
}

/// A conversation message as seen by the agent: an LLM message or a harness message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role")]
pub enum AgentMessage {
    #[serde(rename = "user")]
    User(UserMessage),
    #[serde(rename = "assistant")]
    Assistant(AssistantMessage),
    #[serde(rename = "toolResult")]
    ToolResult(ToolResultMessage),
    #[serde(rename = "bashExecution")]
    BashExecution(BashExecutionMessage),
    #[serde(rename = "custom")]
    Custom(CustomMessage),
    #[serde(rename = "branchSummary")]
    BranchSummary(BranchSummaryMessage),
    #[serde(rename = "compactionSummary")]
    CompactionSummary(CompactionSummaryMessage),
}

impl AgentMessage {
    /// Wrap an LLM message.
    pub fn from_message(message: Message) -> Self {
        match message {
            Message::User(m) => AgentMessage::User(m),
            Message::Assistant(m) => AgentMessage::Assistant(m),
            Message::ToolResult(m) => AgentMessage::ToolResult(m),
        }
    }

    /// A user text message stamped with the current time.
    pub fn user_text(text: impl Into<String>) -> Self {
        AgentMessage::User(UserMessage {
            content: vec![Content::text(text)].into(),
            timestamp: hoocode_ai_types::now_ms(),
        })
    }

    /// The LLM message, if this is a user/assistant/toolResult message.
    pub fn extract_message(&self) -> Option<Message> {
        match self {
            AgentMessage::User(m) => Some(Message::User(m.clone())),
            AgentMessage::Assistant(m) => Some(Message::Assistant(m.clone())),
            AgentMessage::ToolResult(m) => Some(Message::ToolResult(m.clone())),
            _ => None,
        }
    }

    /// The `role` discriminator as written on the wire.
    pub fn role(&self) -> &'static str {
        match self {
            AgentMessage::User(_) => "user",
            AgentMessage::Assistant(_) => "assistant",
            AgentMessage::ToolResult(_) => "toolResult",
            AgentMessage::BashExecution(_) => "bashExecution",
            AgentMessage::Custom(_) => "custom",
            AgentMessage::BranchSummary(_) => "branchSummary",
            AgentMessage::CompactionSummary(_) => "compactionSummary",
        }
    }

    /// Unix-ms timestamp of the message.
    pub fn timestamp(&self) -> i64 {
        match self {
            AgentMessage::User(m) => m.timestamp,
            AgentMessage::Assistant(m) => m.timestamp,
            AgentMessage::ToolResult(m) => m.timestamp,
            AgentMessage::BashExecution(m) => m.timestamp,
            AgentMessage::Custom(m) => m.timestamp,
            AgentMessage::BranchSummary(m) => m.timestamp,
            AgentMessage::CompactionSummary(m) => m.timestamp,
        }
    }
}

impl From<Message> for AgentMessage {
    fn from(m: Message) -> Self {
        AgentMessage::from_message(m)
    }
}

// ---------------------------------------------------------------------------
// Agent tool result
// ---------------------------------------------------------------------------

/// Final or partial result produced by a tool.
#[derive(Debug, Clone)]
pub struct AgentToolResult {
    pub content: Vec<Content>,
    pub details: serde_json::Value,
    pub terminate: bool,
}

impl AgentToolResult {
    /// The TS `AgentToolResult` as `JSON.stringify` prints it: `{content, details}`,
    /// with `details` dropped when unset (`null` here stands for `undefined`) and
    /// `terminate` only when set.
    pub fn to_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert(
            "content".into(),
            serde_json::to_value(&self.content).unwrap_or_default(),
        );
        if !self.details.is_null() {
            map.insert("details".into(), self.details.clone());
        }
        if self.terminate {
            map.insert("terminate".into(), true.into());
        }
        serde_json::Value::Object(map)
    }
}

// ---------------------------------------------------------------------------
// Agent tool definition
// ---------------------------------------------------------------------------

/// `background` as a function of the tool call.
pub type BackgroundPredicate = std::sync::Arc<dyn Fn(&AgentToolCall) -> bool + Send + Sync>;

/// A background tool's own placeholder text: what the model is told the
/// moment the call is detached, before the tool has run. `None` falls back to
/// the loop's placeholder. Called once per call, in tool-call order.
pub type BackgroundPlaceholder =
    std::sync::Arc<dyn Fn(&AgentToolCall) -> Option<String> + Send + Sync>;

/// Tool definition used by the agent runtime. Its callbacks are `Arc`s, so
/// clones share them. Use the tool-building helpers to create one.
#[allow(clippy::type_complexity)]
pub struct AgentTool {
    /// The model-facing name.
    pub name: String,
    /// Where the tool comes from (see [`ToolOrigin`]).
    pub origin: ToolOrigin,
    /// The renderer hint of a plugin tool (see `ToolDefinition::render`). Data only.
    pub render: Option<String>,
    pub description: String,
    pub label: String,
    pub parameters: serde_json::Value,
    pub prepare_arguments: Option<PrepareArgumentsFn>,
    pub execute: ToolExecuteFn,
    pub background: bool,
    /// Per-call background decision (`background: (toolCall) => boolean`),
    /// for tools whose background-ness depends on their arguments. Takes
    /// precedence over `background`.
    pub background_when: Option<BackgroundPredicate>,
    /// The placeholder result of a background call (see
    /// [`BackgroundPlaceholder`]). Takes precedence over the loop's
    /// `create_background_placeholder`.
    pub background_placeholder: Option<BackgroundPlaceholder>,
    pub execution_mode: Option<ToolExecutionMode>,
    /// The parameters are a plain JSON schema (MCP tools) rather than one
    /// hoocode builds with TypeBox: validation then applies
    /// `coerceWithJsonSchema` instead of TypeBox `Value.Convert`.
    pub plain_json_schema: bool,
    /// The start of `execute` must run in tool-call order within a parallel
    /// batch, as a JS `execute` runs synchronously up to its first `await`:
    /// the call begins only once the previous such call reached
    /// [`dispatch::dispatch_point`] (or finished). Edit/write take their
    /// file-mutation ticket there, so same-file mutations apply in call order.
    pub ordered_start: bool,
    /// How long the loop waits, once the run is aborted, for this tool to
    /// return its own result before it writes one itself. `None` is the
    /// loop's default (250 ms). A subagent call needs longer: its child
    /// writes the cancelled result before it exits.
    pub abort_grace: Option<std::time::Duration>,
    /// Checks and completes a call before the permission gate (see [`PreflightFn`]).
    pub preflight: Option<PreflightFn>,
}

/// Ordered starts for parallel tool calls (see [`AgentTool::ordered_start`]).
pub mod dispatch {
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Called by a tool once the order-sensitive part of its start is done
    /// (e.g. a file-mutation ticket is taken): lets the next ordered call in
    /// the batch begin. A no-op outside an ordered call, and after the first.
    pub fn dispatch_point() {
        if let Some(release) = HOOK.with(|h| h.borrow_mut().take()) {
            release();
        }
    }

    /// Run `f` (a tool's `execute`) with `release` as this thread's dispatch
    /// hook. `release` runs at the first [`dispatch_point`], or when `f`
    /// returns or unwinds without reaching one.
    pub fn with_dispatch_hook<T>(release: Box<dyn FnOnce()>, f: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                dispatch_point();
            }
        }
        HOOK.with(|h| *h.borrow_mut() = Some(release));
        let _reset = Reset;
        f()
    }
}

impl std::fmt::Debug for AgentTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentTool")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("label", &self.label)
            .field("parameters", &self.parameters)
            .field("background", &self.background)
            .field("execution_mode", &self.execution_mode)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Context inner (wraps AgentTool list so outer types can be Clone)
// ---------------------------------------------------------------------------

/// Wrapper around `Vec<AgentTool>` that provides Clone (via Arc).
#[derive(Clone)]
pub struct AgentTools(pub std::sync::Arc<Vec<AgentTool>>);

impl std::fmt::Debug for AgentTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter()).finish()
    }
}

impl AgentTools {
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new(tools: Vec<AgentTool>) -> Self {
        Self(std::sync::Arc::new(tools))
    }

    pub fn iter(&self) -> impl Iterator<Item = &AgentTool> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The tool a call names. A saved session may still call a tool by its name from before it
    /// was renamed.
    pub fn find(&self, name: &str) -> Option<&AgentTool> {
        let named = |name: &str| self.0.iter().find(|t| t.name == name);
        named(name).or_else(|| named(&current_tool_name(name)))
    }
}

impl AgentTool {
    /// Create a new agent tool.
    #[allow(clippy::type_complexity)]
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
        execute: Box<
            dyn Fn(
                    String,
                    serde_json::Value,
                    Option<hoocode_ai_types::AbortSignal>,
                    Option<AgentToolUpdateCallback>,
                )
                    -> Result<AgentToolResult, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    ) -> Self {
        let name = name.into();
        Self {
            ordered_start: false,
            abort_grace: None,
            preflight: None,
            origin: ToolOrigin::BuiltIn,
            render: None,
            name: name.clone(),
            description: description.into(),
            label: name,
            parameters,
            prepare_arguments: None,
            execute: std::sync::Arc::from(execute),
            background: false,
            background_when: None,
            background_placeholder: None,
            execution_mode: None,
            plain_json_schema: false,
        }
    }

    /// `isBackgroundTool`: the per-call predicate when set, else `background`.
    pub fn is_background(&self, tool_call: &AgentToolCall) -> bool {
        match &self.background_when {
            Some(predicate) => predicate(tool_call),
            None => self.background,
        }
    }
}

impl Clone for AgentTool {
    fn clone(&self) -> Self {
        Self {
            ordered_start: self.ordered_start,
            abort_grace: self.abort_grace,
            preflight: self.preflight.clone(),
            name: self.name.clone(),
            origin: self.origin.clone(),
            render: self.render.clone(),
            description: self.description.clone(),
            label: self.label.clone(),
            parameters: self.parameters.clone(),
            prepare_arguments: self.prepare_arguments.clone(),
            execute: std::sync::Arc::clone(&self.execute),
            background: self.background,
            background_when: self.background_when.clone(),
            background_placeholder: self.background_placeholder.clone(),
            execution_mode: self.execution_mode.clone(),
            plain_json_schema: self.plain_json_schema,
        }
    }
}

/// A tool's `execute`. Shared so that cloning a tool keeps a working closure.
pub type ToolExecuteFn = std::sync::Arc<
    dyn Fn(
            String,
            serde_json::Value,
            Option<hoocode_ai_types::AbortSignal>,
            Option<AgentToolUpdateCallback>,
        ) -> Result<AgentToolResult, Box<dyn std::error::Error + Send + Sync>>
        + Send
        + Sync,
>;

/// Runs after schema validation and before the permission gate. `Err` refuses the call: nobody
/// is asked and the text goes to the model, so it must say how to fix the call. `Ok` gives the
/// arguments that the gate shows, the placeholder sees and `execute` runs, so what the user
/// approves is what runs.
pub type PreflightFn =
    std::sync::Arc<dyn Fn(serde_json::Value) -> Result<serde_json::Value, String> + Send + Sync>;

/// A tool's `prepareArguments` compatibility shim.
pub type PrepareArgumentsFn =
    std::sync::Arc<dyn Fn(serde_json::Value) -> serde_json::Value + Send + Sync>;

/// Callback used by tools to stream partial execution updates.
pub type AgentToolUpdateCallback = Box<dyn Fn(AgentToolResult) + Send>;

// ---------------------------------------------------------------------------
// Agent context
// ---------------------------------------------------------------------------

/// The context passed to the agent loop.
#[derive(Debug, Clone)]
pub struct AgentContext {
    pub system_prompt: String,
    pub messages: Vec<AgentMessage>,
    pub tools: AgentTools,
}

impl AgentContext {
    pub fn new(system_prompt: String, messages: Vec<AgentMessage>, tools: Vec<AgentTool>) -> Self {
        Self {
            system_prompt,
            messages,
            tools: AgentTools::new(tools),
        }
    }

    /// Create an AgentContext directly from an `AgentTools` value (avoids cloning).
    pub fn new_with_tools(
        system_prompt: String,
        messages: Vec<AgentMessage>,
        tools: AgentTools,
    ) -> Self {
        Self {
            system_prompt,
            messages,
            tools,
        }
    }
}

// ---------------------------------------------------------------------------
// Agent state
// ---------------------------------------------------------------------------

/// Public agent state.
#[derive(Debug, Clone)]
pub struct AgentState {
    pub system_prompt: String,
    pub model: Model,
    pub thinking_level: ThinkingLevel,
    pub tools: AgentTools,
    pub messages: Vec<AgentMessage>,
    pub is_streaming: bool,
    pub streaming_message: Option<Arc<AgentMessage>>,
    pub pending_tool_calls: HashSet<String>,
    pub error_message: Option<String>,
}

// ---------------------------------------------------------------------------
// Agent loop turn update
// ---------------------------------------------------------------------------

/// Replacement runtime state used by the agent loop before starting another provider request.
#[derive(Debug, Clone)]
pub struct AgentLoopTurnUpdate {
    pub context: Option<AgentContext>,
    pub model: Option<Model>,
    pub thinking_level: Option<ThinkingLevel>,
}

// ---------------------------------------------------------------------------
// Agent loop config
// ---------------------------------------------------------------------------

/// Configuration for the agent loop.
///
/// Contains optional callback closures and is not `Clone` nor fully `Debug`.
#[allow(clippy::type_complexity)]
pub struct AgentLoopConfig {
    pub model: Model,
    pub reasoning: Option<ThinkingLevel>,
    pub convert_to_llm: Option<
        Box<
            dyn Fn(
                    Vec<AgentMessage>,
                )
                    -> Result<Vec<Message>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub transform_context: Option<
        Box<
            dyn Fn(
                    Vec<AgentMessage>,
                    Option<hoocode_ai_types::AbortSignal>,
                )
                    -> Result<Vec<AgentMessage>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub get_api_key: Option<
        Box<
            dyn Fn(String) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub should_stop_after_turn: Option<
        Box<
            dyn Fn(
                    ShouldStopAfterTurnContext,
                ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub prepare_next_turn: Option<
        Box<
            dyn Fn(
                    PrepareNextTurnContext,
                )
                    -> Result<Option<AgentLoopTurnUpdate>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub get_steering_messages: Option<
        Box<
            dyn Fn() -> Result<Vec<AgentMessage>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub get_follow_up_messages: Option<
        Box<
            dyn Fn() -> Result<Vec<AgentMessage>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub create_background_result_message:
        Option<Box<dyn Fn(BackgroundToolResult) -> AgentMessage + Send + Sync>>,
    pub create_background_placeholder:
        Option<Box<dyn Fn(AgentToolCall) -> Option<String> + Send + Sync>>,
    /// Shared so detached background tasks can report when they settle.
    pub on_background_task_count_change: Option<std::sync::Arc<dyn Fn(usize) + Send + Sync>>,
    /// Called with `true` when a run has nothing left to do but wait for its
    /// background calls, and with `false` when it goes on.
    pub on_background_wait: Option<std::sync::Arc<dyn Fn(bool) + Send + Sync>>,
    /// Woken when a steering or follow-up message is queued. A run idling on
    /// background work wakes on it, so a user prompt does not wait for a
    /// background subagent or job to finish.
    pub message_queued: Option<std::sync::Arc<tokio::sync::Notify>>,
    pub before_tool_call: Option<
        Box<
            dyn Fn(
                    &mut BeforeToolCallContext,
                    Option<hoocode_ai_types::AbortSignal>,
                )
                    -> Result<Option<BeforeToolCallResult>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    pub after_tool_call: Option<
        Box<
            dyn Fn(
                    AfterToolCallContext,
                    Option<hoocode_ai_types::AbortSignal>,
                )
                    -> Result<Option<AfterToolCallResult>, Box<dyn std::error::Error + Send + Sync>>
                + Send
                + Sync,
        >,
    >,
    /// Gate that approves or denies tool calls before execution.
    pub permission_gate: Option<std::sync::Arc<dyn PermissionGate>>,
    pub tool_execution: ToolExecutionMode,
    /// Most tool calls of one parallel batch that run at once (`performance.maxParallelTools`).
    /// 1 runs the batch one call at a time. Values below 1 act as 1.
    pub max_parallel_tools: usize,
    /// Stream function used to call the LLM.
    pub stream_fn: Option<
        Box<
            dyn Fn(
                    Model,
                    hoocode_ai_types::Context,
                    SimpleStreamOptions,
                ) -> Result<
                    hoocode_ai_stream::AssistantMessageEventStream,
                    Box<dyn std::error::Error + Send + Sync>,
                > + Send
                + Sync,
        >,
    >,
    pub signal: Option<hoocode_ai_types::AbortSignal>,
    /// The signal background calls run under. They outlive the reply that started
    /// them, so stopping the reply (`signal`) leaves them running. `None`: `signal`.
    pub background_signal: Option<hoocode_ai_types::AbortSignal>,
    /// Set before `signal` aborts when the session is shutting down rather
    /// than the user stopping the turn. The results the loop writes for calls
    /// the abort cut short then say the session ended.
    pub session_ending: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub api_key: Option<String>,
    pub session_id: Option<String>,
    pub max_retry_delay_ms: Option<u64>,
    pub thinking_budgets: Option<hoocode_ai_types::ThinkingBudgets>,
    pub thinking_display: Option<hoocode_ai_types::ThinkingDisplay>,
    pub transport: Option<hoocode_ai_types::Transport>,
    /// `onPayload`, passed to the provider stream.
    pub on_payload: Option<hoocode_ai_types::OnPayload>,
    /// `onResponse`, passed to the provider stream.
    pub on_response: Option<hoocode_ai_types::OnResponse>,
    pub cache_retention: Option<hoocode_ai_types::CacheRetention>,
    pub send_session_affinity_headers: Option<bool>,
    pub prompt_suffix: Option<String>,
}

impl AgentLoopConfig {
    /// A config with no hooks, parallel tool execution and no stream function.
    pub fn new(model: Model) -> Self {
        Self {
            model,
            reasoning: None,
            convert_to_llm: None,
            transform_context: None,
            get_api_key: None,
            should_stop_after_turn: None,
            prepare_next_turn: None,
            get_steering_messages: None,
            get_follow_up_messages: None,
            create_background_result_message: None,
            create_background_placeholder: None,
            on_background_task_count_change: None,
            on_background_wait: None,
            message_queued: None,
            before_tool_call: None,
            after_tool_call: None,
            permission_gate: None,
            tool_execution: ToolExecutionMode::Parallel,
            max_parallel_tools: 8,
            stream_fn: None,
            signal: None,
            background_signal: None,
            session_ending: None,
            api_key: None,
            session_id: None,
            max_retry_delay_ms: None,
            thinking_budgets: None,
            thinking_display: None,
            transport: None,
            on_payload: None,
            on_response: None,
            cache_retention: None,
            send_session_affinity_headers: None,
            prompt_suffix: None,
        }
    }
}

impl std::fmt::Debug for AgentLoopConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentLoopConfig")
            .field("model", &self.model)
            .field("reasoning", &self.reasoning)
            .field("tool_execution", &self.tool_execution)
            .field("session_id", &self.session_id)
            .field("max_retry_delay_ms", &self.max_retry_delay_ms)
            .field("thinking_budgets", &self.thinking_budgets)
            .field("thinking_display", &self.thinking_display)
            .field("transport", &self.transport)
            .field("permission_gate", &self.permission_gate.is_some())
            .field(
                "send_session_affinity_headers",
                &self.send_session_affinity_headers,
            )
            .field("cache_retention", &self.cache_retention)
            .field("prompt_suffix", &self.prompt_suffix)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Should-stop context
// ---------------------------------------------------------------------------

/// Context passed to `should_stop_after_turn`.
#[derive(Debug, Clone)]
pub struct ShouldStopAfterTurnContext {
    pub message: AssistantMessage,
    pub tool_results: Vec<ToolResultMessage>,
    pub context: AgentContext,
    pub new_messages: Vec<AgentMessage>,
}

/// Context passed to `prepare_next_turn`.
pub type PrepareNextTurnContext = ShouldStopAfterTurnContext;

#[cfg(test)]
mod tests {
    use super::*;

    /// Entries written before compaction knew the transcript's missions carry
    /// no `missionRange` (and old ones no `tokensAfter` either): they still
    /// load, with `None` where the new fields would be (M8e6).
    #[test]
    fn old_compaction_summaries_load_without_the_new_fields() {
        let old: AgentMessage = serde_json::from_str(
            r#"{"role":"compactionSummary","summary":"s","tokensBefore":120,"timestamp":1}"#,
        )
        .unwrap();
        match old {
            AgentMessage::CompactionSummary(message) => {
                assert_eq!(message.summary, "s");
                assert_eq!(message.tokens_before, 120);
                assert_eq!(message.tokens_after, None);
                assert_eq!(message.mission_range, None);
            }
            _ => panic!("wrong variant: {old:?}"),
        }
    }

    #[test]
    fn new_compaction_summaries_keep_their_mission_range() {
        let message: AgentMessage = serde_json::from_str(
            r#"{"role":"compactionSummary","summary":"s","tokensBefore":120,"tokensAfter":144,"timestamp":1,"missionRange":[1,3]}"#,
        )
        .unwrap();
        match message {
            AgentMessage::CompactionSummary(message) => {
                assert_eq!(message.tokens_after, Some(144));
                assert_eq!(message.mission_range, Some((1, 3)));
            }
            _ => panic!("wrong variant: {message:?}"),
        }
        // Absent fields stay absent on the way back out.
        let old: AgentMessage = serde_json::from_str(
            r#"{"role":"compactionSummary","summary":"s","tokensBefore":120,"timestamp":1}"#,
        )
        .unwrap();
        let json = serde_json::to_value(&old).unwrap();
        assert!(json.get("missionRange").is_none(), "{json}");
        assert!(json.get("tokensAfter").is_none(), "{json}");
    }
}
