//! Threads, turns, items and user input.

use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One piece of user input. Types we don't handle are kept as raw JSON in
/// [`UserInput::Other`].
#[derive(Debug, Clone, PartialEq)]
pub enum UserInput {
    Text { text: String },
    Image { url: String },
    LocalImage { path: String },
    Other(Value),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum KnownUserInput {
    Text {
        text: String,
        #[serde(default)]
        text_elements: Vec<Value>,
    },
    Image {
        url: String,
    },
    LocalImage {
        path: String,
    },
}

impl Serialize for UserInput {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            UserInput::Text { text } => KnownUserInput::Text {
                text: text.clone(),
                text_elements: Vec::new(),
            }
            .serialize(s),
            UserInput::Image { url } => KnownUserInput::Image { url: url.clone() }.serialize(s),
            UserInput::LocalImage { path } => {
                KnownUserInput::LocalImage { path: path.clone() }.serialize(s)
            }
            UserInput::Other(v) => v.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for UserInput {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        Ok(
            match serde_json::from_value::<KnownUserInput>(value.clone()) {
                Ok(KnownUserInput::Text { text, .. }) => UserInput::Text { text },
                Ok(KnownUserInput::Image { url }) => UserInput::Image { url },
                Ok(KnownUserInput::LocalImage { path }) => UserInput::LocalImage { path },
                Err(_) => UserInput::Other(value),
            },
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadActiveFlag {
    WaitingOnApproval,
    WaitingOnUserInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ThreadStatus {
    NotLoaded,
    Idle,
    SystemError,
    #[serde(rename_all = "camelCase")]
    Active {
        active_flags: Vec<ThreadActiveFlag>,
    },
}

/// Where a thread or a tool item stands, in one word, so a client shows it without working it
/// out from statuses and flags. hoocode's own field (not Codex's), sent beside `status`.
///
/// One mapping for every surface: the TUI's glyph set (`hoocode-tui-glyphs`) has one mark per
/// state, and hoomate maps the same words to its task emoji.
///
/// | state | TUI glyph | meaning |
/// |---|---|---|
/// | `todo` | `○` | nothing has run yet |
/// | `running` | `◉` | a turn or a tool is working |
/// | `waiting` | `◌` | an approval or a question waits for the user |
/// | `failed` | `⊗` | an error ended it; the turn's `error` says why |
/// | `stopped` | `⊗` | the user stopped it: an interrupt or a declined approval |
/// | `done` | `●` | it finished |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunState {
    Todo,
    Running,
    Waiting,
    Failed,
    Stopped,
    Done,
}

impl RunState {
    /// A thread's state from its status and its last turn's status (`None`: no turn yet).
    ///
    /// An active thread is `waiting` while any approval or question is open, else `running`.
    /// An idle thread takes its last turn's outcome; a last turn still marked in progress on an
    /// idle thread was cut off (the process ended mid-turn), so it is `stopped`.
    pub fn of_thread(status: &ThreadStatus, last_turn: Option<TurnStatus>) -> RunState {
        match status {
            ThreadStatus::Active { active_flags } if !active_flags.is_empty() => RunState::Waiting,
            ThreadStatus::Active { .. } => RunState::Running,
            ThreadStatus::SystemError => RunState::Failed,
            ThreadStatus::Idle | ThreadStatus::NotLoaded => match last_turn {
                None => RunState::Todo,
                Some(TurnStatus::Completed) => RunState::Done,
                Some(TurnStatus::Failed) => RunState::Failed,
                Some(TurnStatus::Interrupted | TurnStatus::InProgress) => RunState::Stopped,
            },
        }
    }

    /// A tool item's state from its status. An item never reads `waiting`: an approval is asked
    /// before the item starts, so the wait shows on the thread (and the request names the item).
    /// A `dynamicToolCall` takes this from the item status it was built from, so a declined call
    /// reads `stopped` though its own status says `failed`.
    pub fn of_item(status: ItemStatus) -> RunState {
        match status {
            ItemStatus::InProgress => RunState::Running,
            ItemStatus::Completed => RunState::Done,
            ItemStatus::Failed => RunState::Failed,
            ItemStatus::Declined => RunState::Stopped,
        }
    }
}

/// One subagent of a running turn (`turn/subagents/updated`, ours).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subagent {
    /// Unique to the run, and the same in every message about it.
    pub id: String,
    /// The subagent that started it. `null`: the thread's own agent did.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// The thread's own `Agent` call it belongs to, at any depth.
    #[serde(default)]
    pub item_id: Option<String>,
    /// The agent's name, such as `explore`.
    pub name: String,
    /// What it works on, in the words of the agent that started it.
    pub task: String,
    /// 1 for a subagent of the thread's own agent.
    pub depth: u32,
    /// `todo` (queued), `running`, `waiting` (it asks the person), `done`, `failed` or `stopped`.
    pub state: RunState,
    /// What it does now, such as `reading src/cart.js`. `null` when it has ended.
    #[serde(default)]
    pub activity: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub started_at_ms: i64,
    #[serde(default)]
    pub ended_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnStatus {
    Completed,
    Interrupted,
    Failed,
    InProgress,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_details: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub id: String,
    pub items: Vec<ThreadItem>,
    pub status: TurnStatus,
    #[serde(default)]
    pub error: Option<TurnError>,
    /// Unix seconds.
    #[serde(default)]
    pub started_at: Option<i64>,
    /// Unix seconds.
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ItemStatus {
    InProgress,
    Completed,
    Failed,
    Declined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DynamicToolCallStatus {
    InProgress,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PatchChangeKind {
    Add,
    Delete,
    #[serde(rename_all = "camelCase")]
    Update {
        #[serde(default)]
        move_path: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileUpdateChange {
    pub path: String,
    pub kind: PatchChangeKind,
    pub diff: String,
}

/// One item in a turn.
///
/// The tool items (`commandExecution`, `fileChange`, `dynamicToolCall`) carry their
/// [`RunState`] as `state` beside `status`, and two more optional
/// fields from the agent's tool events, written only when present: `origin`, the tool's origin
/// as the JSON `tool_execution_start` event gives it (`{"kind": "builtIn" | "plugin" | "mcp",
/// ...}`), and `render`, the plugin's renderer hint. A plugin or MCP tool is a `dynamicToolCall`
/// whatever its name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ThreadItem {
    #[serde(rename_all = "camelCase")]
    UserMessage { id: String, content: Vec<UserInput> },
    #[serde(rename_all = "camelCase")]
    AgentMessage { id: String, text: String },
    #[serde(rename_all = "camelCase")]
    Reasoning {
        id: String,
        #[serde(default)]
        summary: Vec<String>,
        #[serde(default)]
        content: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    CommandExecution {
        id: String,
        command: String,
        cwd: String,
        source: String,
        status: ItemStatus,
        /// [`RunState`] of `status`; hoocode's field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<RunState>,
        #[serde(default)]
        command_actions: Vec<Value>,
        #[serde(default)]
        aggregated_output: Option<String>,
        #[serde(default)]
        exit_code: Option<i32>,
        #[serde(default)]
        duration_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        render: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    FileChange {
        id: String,
        changes: Vec<FileUpdateChange>,
        status: ItemStatus,
        /// [`RunState`] of `status`; hoocode's field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<RunState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        render: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    DynamicToolCall {
        id: String,
        tool: String,
        arguments: Value,
        status: DynamicToolCallStatus,
        /// [`RunState`] of `status`; hoocode's field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<RunState>,
        #[serde(default)]
        success: Option<bool>,
        #[serde(default)]
        content_items: Option<Vec<Value>>,
        #[serde(default)]
        duration_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        render: Option<String>,
    },
    /// A file the turn wrote, so a client can list a turn's results and open them. hoocode's
    /// item, not Codex's. One per file that a built-in `Write` or `Edit` changed without error,
    /// sent when the turn ends (any outcome), in the order the files were first written, and
    /// only if the file still exists then. `thread/read` and `thread/resume` rebuild them.
    #[serde(rename_all = "camelCase")]
    ResultFile {
        id: String,
        /// Absolute path.
        path: String,
        kind: ResultFileKind,
        /// The first Markdown heading of a `markdown` file, else the file name.
        title: String,
    },
}

/// What a [`ThreadItem::ResultFile`] is, from its extension, so a client picks a viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResultFileKind {
    Markdown,
    Html,
    Image,
    Pdf,
    Code,
    Other,
}

/// One step of a turn's plan (`turn/plan/updated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPlanStep {
    pub step: String,
    pub status: TurnPlanStepStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnPlanStepStatus {
    Pending,
    InProgress,
    Completed,
}

impl ThreadItem {
    pub fn id(&self) -> &str {
        match self {
            ThreadItem::UserMessage { id, .. }
            | ThreadItem::AgentMessage { id, .. }
            | ThreadItem::Reasoning { id, .. }
            | ThreadItem::CommandExecution { id, .. }
            | ThreadItem::FileChange { id, .. }
            | ThreadItem::DynamicToolCall { id, .. }
            | ThreadItem::ResultFile { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub session_id: String,
    pub preview: String,
    pub ephemeral: bool,
    pub model_provider: String,
    pub cwd: String,
    pub cli_version: String,
    pub source: String,
    pub status: ThreadStatus,
    /// [`RunState`] of `status` and the last turn; hoocode's field. Always sent for a loaded
    /// thread and by `thread/read`; `null` for a thread `thread/list` did not load.
    #[serde(default)]
    pub state: Option<RunState>,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds.
    pub updated_at: i64,
    pub turns: Vec<Turn>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Always sent (`null` when unset).
    #[serde(default)]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SandboxPolicy {
    DangerFullAccess,
    #[serde(rename_all = "camelCase")]
    ReadOnly {
        #[serde(default)]
        network_access: bool,
    },
    #[serde(rename_all = "camelCase")]
    WorkspaceWrite {
        #[serde(default)]
        writable_roots: Vec<String>,
        #[serde(default)]
        network_access: bool,
    },
}

/// When a thread asks before a tool runs (Codex's `AskForApproval`, string forms only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalPolicy {
    /// Ask before every tool that can act, even a read-only shell command.
    Untrusted,
    /// The workspace's mode decides (hoocode's usual rules).
    #[default]
    OnRequest,
    /// hoocode's addition: ask the first time the mode would ask, then not again in this thread
    /// once the person accepts one request. A change to hoocode's own project config still asks.
    OnFirstRequest,
    /// Never ask: what the mode would ask about runs.
    Never,
}

impl ApprovalPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::OnRequest => "on-request",
            Self::OnFirstRequest => "on-first-request",
            Self::Never => "never",
        }
    }

    /// Read `approvalPolicy` from a request. Codex's granular object and `on-failure` are
    /// refused.
    pub fn parse(value: &serde_json::Value) -> Result<Self, String> {
        match value.as_str() {
            Some("untrusted") => Ok(Self::Untrusted),
            Some("on-request") => Ok(Self::OnRequest),
            Some("on-first-request") => Ok(Self::OnFirstRequest),
            Some("never") => Ok(Self::Never),
            Some(other) => Err(format!(
                "approvalPolicy {other:?} is not supported (use untrusted, on-request, on-first-request or never)"
            )),
            None => Err(
                "approvalPolicy must be untrusted, on-request, on-first-request or never (granular is not supported)"
                    .into(),
            ),
        }
    }
}

/// What a thread may write (Codex's `SandboxMode`). hoocode has no OS sandbox: these are rules
/// on the `Write` and `Edit` tools, not on shell commands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    /// No file tool writes.
    ReadOnly,
    /// File tools write only inside the thread's cwd.
    WorkspaceWrite,
    /// No limit beyond the workspace's mode.
    #[default]
    DangerFullAccess,
}

impl SandboxMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "read-only" => Ok(Self::ReadOnly),
            "workspace-write" => Ok(Self::WorkspaceWrite),
            "danger-full-access" => Ok(Self::DangerFullAccess),
            other => Err(format!(
                "sandbox {other:?} is not supported (use read-only, workspace-write or danger-full-access)"
            )),
        }
    }

    /// The policy as `thread/start` reports it for a thread in `cwd`. Network access is not
    /// limited, so it is always reported as on.
    pub fn policy(self, cwd: &str) -> SandboxPolicy {
        match self {
            Self::ReadOnly => SandboxPolicy::ReadOnly {
                network_access: true,
            },
            Self::WorkspaceWrite => SandboxPolicy::WorkspaceWrite {
                writable_roots: vec![cwd.to_string()],
                network_access: true,
            },
            Self::DangerFullAccess => SandboxPolicy::DangerFullAccess,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn user_input_text_uses_snake_case_text_elements() {
        let v = serde_json::to_value(UserInput::Text { text: "hi".into() }).unwrap();
        assert_eq!(v, json!({"type":"text","text":"hi","text_elements":[]}));
        let back: UserInput = serde_json::from_value(v).unwrap();
        assert_eq!(back, UserInput::Text { text: "hi".into() });
    }

    #[test]
    fn unknown_user_input_is_kept() {
        let raw = json!({"type":"mention","name":"x","path":"/a"});
        let input: UserInput = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(input, UserInput::Other(raw.clone()));
        assert_eq!(serde_json::to_value(input).unwrap(), raw);
    }

    #[test]
    fn items_are_tagged_and_camel_case() {
        let item = ThreadItem::CommandExecution {
            id: "i".into(),
            command: "ls".into(),
            cwd: "/w".into(),
            source: "agent".into(),
            status: ItemStatus::InProgress,
            state: Some(RunState::Running),
            command_actions: vec![],
            aggregated_output: None,
            exit_code: None,
            duration_ms: None,
            origin: None,
            render: None,
        };
        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            json!({"type":"commandExecution","id":"i","command":"ls","cwd":"/w","source":"agent",
                   "status":"inProgress","state":"running","commandActions":[],"aggregatedOutput":null,
                   "exitCode":null,"durationMs":null})
        );
        let fc = ThreadItem::FileChange {
            id: "f".into(),
            changes: vec![FileUpdateChange {
                path: "a.rs".into(),
                kind: PatchChangeKind::Update { move_path: None },
                diff: "-a\n+b".into(),
            }],
            status: ItemStatus::Declined,
            state: None,
            origin: None,
            render: None,
        };
        assert_eq!(
            serde_json::to_value(&fc).unwrap(),
            json!({"type":"fileChange","id":"f","status":"declined",
                   "changes":[{"path":"a.rs","kind":{"type":"update","movePath":null},"diff":"-a\n+b"}]})
        );
        assert_eq!(fc.id(), "f");
    }

    #[test]
    fn tool_items_carry_origin_and_render_only_when_present() {
        let plain = ThreadItem::DynamicToolCall {
            id: "d".into(),
            tool: "Lookup".into(),
            arguments: json!({}),
            status: DynamicToolCallStatus::InProgress,
            state: None,
            success: None,
            content_items: None,
            duration_ms: None,
            origin: None,
            render: None,
        };
        let plain_json = serde_json::to_value(&plain).unwrap();
        assert!(plain_json.get("origin").is_none() && plain_json.get("render").is_none());

        let hinted = ThreadItem::DynamicToolCall {
            id: "d".into(),
            tool: "WebFetch".into(),
            arguments: json!({"url": "https://example.com"}),
            status: DynamicToolCallStatus::InProgress,
            state: None,
            success: None,
            content_items: None,
            duration_ms: None,
            origin: Some(json!({"kind": "plugin", "plugin": "webtools", "tool": "WebFetch"})),
            render: Some("web-fetch".into()),
        };
        let value = serde_json::to_value(&hinted).unwrap();
        assert_eq!(value["origin"]["plugin"], "webtools");
        assert_eq!(value["render"], "web-fetch");
        let back: ThreadItem = serde_json::from_value(value).unwrap();
        assert_eq!(back, hinted);
    }

    #[test]
    fn statuses() {
        assert_eq!(
            serde_json::to_value(ThreadStatus::Active {
                active_flags: vec![ThreadActiveFlag::WaitingOnApproval]
            })
            .unwrap(),
            json!({"type":"active","activeFlags":["waitingOnApproval"]})
        );
        assert_eq!(
            serde_json::to_value(ThreadStatus::NotLoaded).unwrap(),
            json!({"type":"notLoaded"})
        );
        assert_eq!(
            serde_json::to_value(SandboxPolicy::DangerFullAccess).unwrap(),
            json!({"type":"dangerFullAccess"})
        );
    }

    #[test]
    fn thread_always_sends_project_id() {
        let t = Thread {
            id: "t".into(),
            session_id: "t".into(),
            preview: "".into(),
            ephemeral: false,
            model_provider: "p".into(),
            cwd: "/w".into(),
            cli_version: "0".into(),
            source: "appServer".into(),
            status: ThreadStatus::Idle,
            state: Some(RunState::Done),
            created_at: 1,
            updated_at: 2,
            turns: vec![],
            path: None,
            name: None,
            model: None,
            project_id: None,
        };
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["projectId"], Value::Null);
        assert_eq!(v["sessionId"], json!("t"));
        assert_eq!(v["createdAt"], json!(1));
        assert_eq!(v["state"], json!("done"));
    }

    #[test]
    fn run_states_are_one_word_each() {
        let words: Vec<Value> = [
            RunState::Todo,
            RunState::Running,
            RunState::Waiting,
            RunState::Failed,
            RunState::Stopped,
            RunState::Done,
        ]
        .iter()
        .map(|s| serde_json::to_value(s).unwrap())
        .collect();
        assert_eq!(
            words,
            [
                json!("todo"),
                json!("running"),
                json!("waiting"),
                json!("failed"),
                json!("stopped"),
                json!("done")
            ]
        );
    }

    #[test]
    fn a_thread_state_comes_from_its_status_and_last_turn() {
        let active = |flags: Vec<ThreadActiveFlag>| ThreadStatus::Active {
            active_flags: flags,
        };
        let of = RunState::of_thread;
        assert_eq!(of(&ThreadStatus::Idle, None), RunState::Todo);
        assert_eq!(of(&active(vec![]), None), RunState::Running);
        for flag in [
            ThreadActiveFlag::WaitingOnApproval,
            ThreadActiveFlag::WaitingOnUserInput,
        ] {
            assert_eq!(
                of(&active(vec![flag]), Some(TurnStatus::Completed)),
                RunState::Waiting
            );
        }
        let idle = |turn| of(&ThreadStatus::Idle, Some(turn));
        assert_eq!(idle(TurnStatus::Completed), RunState::Done);
        assert_eq!(idle(TurnStatus::Failed), RunState::Failed);
        assert_eq!(idle(TurnStatus::Interrupted), RunState::Stopped);
        assert_eq!(idle(TurnStatus::InProgress), RunState::Stopped, "cut off");
        assert_eq!(
            of(&ThreadStatus::NotLoaded, Some(TurnStatus::Completed)),
            RunState::Done
        );
        assert_eq!(of(&ThreadStatus::SystemError, None), RunState::Failed);
    }

    #[test]
    fn an_item_state_comes_from_its_status() {
        assert_eq!(RunState::of_item(ItemStatus::InProgress), RunState::Running);
        assert_eq!(RunState::of_item(ItemStatus::Completed), RunState::Done);
        assert_eq!(RunState::of_item(ItemStatus::Failed), RunState::Failed);
        assert_eq!(RunState::of_item(ItemStatus::Declined), RunState::Stopped);
    }

    #[test]
    fn approval_and_sandbox_names() {
        use serde_json::json;
        assert_eq!(
            ApprovalPolicy::parse(&json!("never")),
            Ok(ApprovalPolicy::Never)
        );
        assert!(ApprovalPolicy::parse(&json!({"granular": {}})).is_err());
        assert!(ApprovalPolicy::parse(&json!("on-failure")).is_err());
        assert_eq!(
            ApprovalPolicy::parse(&json!("on-first-request")).map(ApprovalPolicy::as_str),
            Ok("on-first-request")
        );
        assert_eq!(ApprovalPolicy::default().as_str(), "on-request");
        assert_eq!(
            SandboxMode::parse("workspace-write"),
            Ok(SandboxMode::WorkspaceWrite)
        );
        assert!(SandboxMode::parse("full").is_err());
        assert_eq!(
            serde_json::to_value(SandboxMode::WorkspaceWrite.policy("/w")).unwrap(),
            json!({"type": "workspaceWrite", "writableRoots": ["/w"], "networkAccess": true})
        );
        assert_eq!(
            serde_json::to_value(SandboxMode::ReadOnly.policy("/w")).unwrap(),
            json!({"type": "readOnly", "networkAccess": true})
        );
    }
}
