//! The server: connections, loaded threads, turns and approvals.
//!
//! Threads are hoocode sessions. Each loaded thread has a set of subscribed
//! connections; every notification for it goes to all of them. Server
//! requests (approvals, client tool calls) also go to all of them under one
//! id, and the first answer wins.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hoocode_agent_types::{
    AgentEvent, AgentMessage, AgentToolCall, AgentToolResult, PermissionDecision, PermissionGate,
    ToolOrigin,
};
use hoocode_ai_models::{clamp_thinking_level, get_supported_thinking_levels};
use hoocode_ai_types::{
    AbortSignal, AssistantMessageEvent, Content, ImageContent, Model, StopReason, ThinkingLevel,
};
use hoocode_app_server_protocol::jsonrpc::{
    INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND,
};
use hoocode_app_server_protocol::{
    self as proto, methods, ApprovalDecision, ApprovalResponse, Message, RequestId, RunState,
    Thread, ThreadActiveFlag, ThreadItem, ThreadStatus, Turn, TurnError, TurnStatus, UserInput,
};
use hoocode_code_agent_session::{
    AgentSession, AgentSessionEvent, PromptOptions, SessionSubscription,
};
use hoocode_code_permissions::{
    browser_page, evaluate, is_approval_tool, is_project_config_file, mutation_path,
    native_hint_for_origin, writes_inside, ApprovalChannel, ClearanceRelay, NativeToolHint,
    RelayRequest, Verdict,
};
use hoocode_code_tool_api::{ToolDefinition, ToolError};
use hoocode_code_tools_optin::{AskOptionsHost, AskQuestion};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::items::{self, ToolMeta, ToolOutcome};
use crate::transport::{ConnectionId, MessageHandler};

/// What the server needs installed in every session it gets from a [`SessionFactory`].
#[derive(Clone)]
pub struct SessionHooks {
    /// The session's permission gate: approvals go to the thread's clients.
    pub gate: Arc<dyn PermissionGate>,
    /// The host of the session's `AskUserQuestion` tool: questions go to the thread's clients.
    pub ask: Arc<dyn AskOptionsHost>,
}

/// Builds and finds sessions. The CLI implements this with hoocode's real
/// session setup; tests use the faux provider.
pub trait SessionFactory: Send + Sync + 'static {
    /// A new session in the server's workspace, with `hooks` installed.
    fn create(&self, model: Option<&str>, hooks: SessionHooks) -> Result<AgentSession, String>;
    /// Open a saved session file, with `hooks` installed.
    fn open(
        &self,
        path: &Path,
        model: Option<&str>,
        hooks: SessionHooks,
    ) -> Result<AgentSession, String>;
    /// Saved sessions, newest first.
    fn list(&self) -> Vec<SavedSession>;
    /// Models for `model/list`: with a scope, the scoped models first (in
    /// `scopedModels` order), then the others marked hidden. Without one, every
    /// model with auth, none hidden.
    fn models(&self) -> Vec<ModelEntry> {
        Vec::new()
    }
    /// The scope entry a client's model name matches (`model` on `thread/*`
    /// and `turn/start`). `Ok(None)` without a model scope. With a scope, a
    /// name outside it is `Err` with the message to send as INVALID_PARAMS.
    fn scoped(&self, _name: &str) -> Result<Option<ScopedInfo>, String> {
        Ok(None)
    }
    /// The model a client names (`model` on `turn/start`), if usable.
    fn resolve_model(&self, _name: &str) -> Option<Model> {
        None
    }
    /// The subagents the session in `file` has started since `since_ms` (epoch), at every depth
    /// and in the order they started. Which of them wait for an approval is the server's to say,
    /// so none is `waiting` here. The server reads them when told that something changed
    /// ([`AppServer::subagents_changed`]) and when a turn ends.
    fn subagents(&self, _file: &Path, _since_ms: i64) -> Vec<proto::Subagent> {
        Vec::new()
    }
    /// The server is done with a session it got from [`create`](Self::create) or
    /// [`open`](Self::open): what was made for it can go. Must not block.
    fn closed(&self, _session: &AgentSession) {}
}

/// One model for `model/list`.
#[derive(Debug, Clone)]
pub struct ModelEntry {
    pub model: Model,
    pub is_default: bool,
    /// Outside the user's model scope.
    pub hidden: bool,
    /// The scoped entry's category (`cheap`, `fast`, `standard`, `capable`).
    pub category: Option<String>,
    /// The scoped entry's alias.
    pub alias: Option<String>,
    /// The effort a new thread starts with: the scoped entry's effort, else the
    /// settings' `defaultThinkingLevel`, else medium. The server clamps it to
    /// the model when listing.
    pub effort: Option<ThinkingLevel>,
}

/// The scope entry a client's model name matched.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedInfo {
    /// `provider/id` of the model.
    pub model: String,
    /// The entry's effort, clamped to the model. `None` when it has none.
    pub effort: Option<ThinkingLevel>,
    pub alias: Option<String>,
    pub category: Option<String>,
}

/// A saved session as `thread/list` sees it.
#[derive(Debug, Clone)]
pub struct SavedSession {
    pub id: String,
    pub path: PathBuf,
    pub cwd: String,
    pub name: Option<String>,
    pub preview: String,
    /// Unix seconds.
    pub created: i64,
    /// Unix seconds.
    pub modified: i64,
}

/// Server settings.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// `userAgent` prefix and `cliVersion`.
    pub version: String,
    /// `codexHome` in `initialize`.
    pub home: String,
    /// The workspace every thread runs in.
    pub cwd: PathBuf,
}

/// The app-server. Cheap to clone.
#[derive(Clone)]
pub struct AppServer {
    inner: Arc<Inner>,
}

struct Inner {
    config: ServerConfig,
    factory: Arc<dyn SessionFactory>,
    state: Mutex<State>,
    next_connection: AtomicU64,
    next_request: AtomicI64,
    runtime: tokio::runtime::Handle,
}

#[derive(Default)]
struct State {
    connections: HashMap<ConnectionId, Connection>,
    threads: HashMap<String, Arc<LoadedThread>>,
    /// Server request id → the thread that sent it.
    requests: HashMap<RequestId, String>,
}

struct Connection {
    tx: mpsc::UnboundedSender<Value>,
    /// This connection's requests, handled one at a time in arrival order
    /// (clients pipeline `initialize` and the requests after it).
    requests: mpsc::UnboundedSender<(RequestId, String, Option<Value>)>,
    initialized: bool,
    opt_out: HashSet<String>,
    /// `clientInfo.name` from `initialize`: the origin of the tools this client registers.
    client_name: String,
    /// The client said it answers `item/tool/requestUserInput` (`capabilities.requestUserInput`).
    answers_questions: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

type ReplyResult = Result<Value, (i64, String)>;

fn ok<T: Serialize>(value: T) -> ReplyResult {
    serde_json::to_value(value).map_err(|e| (INTERNAL_ERROR, e.to_string()))
}

fn parse<T: DeserializeOwned>(params: Option<Value>) -> Result<T, (i64, String)> {
    serde_json::from_value(params.unwrap_or(Value::Object(Default::default())))
        .map_err(|e| (INVALID_PARAMS, format!("invalid params: {e}")))
}

// ---------------------------------------------------------------------------
// Loaded threads

struct LoadedThread {
    id: String,
    session: AgentSession,
    server: Weak<Inner>,
    state: Mutex<ThreadState>,
    _subscription: Mutex<Option<SessionSubscription>>,
    /// Held while the clients are told of the subagents (see `update_subagents`).
    telling_subagents: Mutex<()>,
}

#[derive(Default)]
struct ThreadState {
    subscribers: HashSet<ConnectionId>,
    turn: Option<ActiveTurn>,
    /// Server requests waiting for a client's answer.
    pending: HashMap<RequestId, PendingRequest>,
    /// Tools approved with `acceptForSession`.
    session_grants: HashSet<String>,
    /// The person accepted a request in this thread: `on-first-request` asks no more.
    accepted_once: bool,
    /// `approvalPolicy` and `sandbox` from `thread/start` or `thread/resume`.
    policy: ThreadPolicy,
    created: i64,
    /// How the last finished turn ended (`None`: no turn yet), for [`RunState`].
    last_turn: Option<TurnStatus>,
}

/// A thread's approval policy and sandbox. Kept in memory only: a thread loaded from disk starts
/// with the defaults unless its `thread/resume` names them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ThreadPolicy {
    approval: proto::ApprovalPolicy,
    sandbox: proto::SandboxMode,
}

impl ThreadPolicy {
    /// The policy a request names, over `base`. Every value is checked before any is used.
    fn from_params(
        base: Self,
        approval: Option<&Value>,
        sandbox: Option<&str>,
    ) -> Result<Self, (i64, String)> {
        let mut policy = base;
        if let Some(value) = approval {
            policy.approval =
                proto::ApprovalPolicy::parse(value).map_err(|e| (INVALID_PARAMS, e))?;
        }
        if let Some(value) = sandbox {
            policy.sandbox = proto::SandboxMode::parse(value).map_err(|e| (INVALID_PARAMS, e))?;
        }
        Ok(policy)
    }
}

/// A tool call between its start and its end: the arguments the end event lacks, and the origin
/// and renderer hint the start event gave.
struct PendingTool {
    name: String,
    args: Value,
    origin: Option<ToolOrigin>,
    render: Option<String>,
}

struct ActiveTurn {
    id: String,
    started_ms: i64,
    items: Vec<ThreadItem>,
    /// The agent-message item being streamed, if any.
    message_item: Option<String>,
    /// Tool call id → the call as it started, for its end.
    tools: HashMap<String, PendingTool>,
    /// Tool calls the user declined.
    declined: HashSet<String>,
    /// `AskUserQuestion` calls whose questions were sent.
    asked: HashSet<String>,
    interrupted: bool,
    cancel_requested: bool,
    error: Option<String>,
    /// The plan the last successful `TodoWrite` of this turn set, replayed on `thread/resume`
    /// (finished turns' plans are rebuilt from the saved session).
    plan: Option<Vec<proto::TurnPlanStep>>,
    /// Files a built-in `Write` or `Edit` changed this turn, in order: its `resultFile` items.
    written: Vec<String>,
    /// The turn's subagents as clients were last told.
    subagents: Vec<proto::Subagent>,
}

impl ActiveTurn {
    /// Interrupted or cancelled: no more approvals may be asked.
    fn stopping(&self) -> bool {
        self.interrupted || self.cancel_requested
    }
}

struct PendingRequest {
    /// The full request message, replayed to new subscribers.
    message: Value,
    answer: Answer,
    /// An approval's session grant: `acceptForSession` on another call with the same one answers
    /// this too. `None` for what is asked every time.
    grant: Option<String>,
    /// The run id of the subagent that asks. `None` for the thread's own calls.
    asker: Option<String>,
}

/// Where a server request's answer goes.
enum Answer {
    Approval(oneshot::Sender<ApprovalDecision>),
    /// A client tool call: the raw `result`, or `None` for an error reply or a cancel.
    ToolCall(oneshot::Sender<Option<Value>>),
    /// Questions for the user: the raw `result`, or `None` for an error reply or a cancel.
    UserInput(oneshot::Sender<Option<Value>>),
}

impl Answer {
    /// The answer when no client gives one (interrupt, unload, shutdown).
    fn close(self) {
        match self {
            Answer::Approval(tx) => {
                let _ = tx.send(ApprovalDecision::Decline);
            }
            Answer::ToolCall(tx) | Answer::UserInput(tx) => {
                let _ = tx.send(None);
            }
        }
    }
}

impl LoadedThread {
    fn server(&self) -> Option<Arc<Inner>> {
        self.server.upgrade()
    }

    fn status(&self) -> ThreadStatus {
        let state = lock(&self.state);
        if state.turn.is_none() {
            return ThreadStatus::Idle;
        }
        let mut flags = vec![];
        let waiting = |f: fn(&Answer) -> bool| state.pending.values().any(|p| f(&p.answer));
        if waiting(|a| matches!(a, Answer::Approval(_))) {
            flags.push(ThreadActiveFlag::WaitingOnApproval);
        }
        if waiting(|a| matches!(a, Answer::UserInput(_))) {
            flags.push(ThreadActiveFlag::WaitingOnUserInput);
        }
        ThreadStatus::Active {
            active_flags: flags,
        }
    }

    /// The thread's [`RunState`]: its status and how its last turn ended.
    fn run_state(&self) -> RunState {
        let last_turn = lock(&self.state).last_turn;
        RunState::of_thread(&self.status(), last_turn)
    }

    /// Whether `AskUserQuestion` can go to a client: one of the subscribers said it answers
    /// questions. Otherwise the tool says there is no UI, as before.
    fn can_ask_user(&self) -> bool {
        let Some(server) = self.server() else {
            return false;
        };
        let subscribers: Vec<ConnectionId> =
            lock(&self.state).subscribers.iter().copied().collect();
        let state = lock(&server.state);
        subscribers.iter().any(|id| {
            state
                .connections
                .get(id)
                .is_some_and(|c| c.answers_questions)
        })
    }

    fn notify<T: Serialize>(&self, method: &str, params: &T) {
        let Some(server) = self.server() else { return };
        let subscribers: Vec<ConnectionId> =
            lock(&self.state).subscribers.iter().copied().collect();
        server.send_to(
            &subscribers,
            &proto::notification(method, params),
            Some(method),
        );
    }

    fn notify_status(&self) {
        self.notify(
            methods::THREAD_STATUS_CHANGED,
            &proto::ThreadStatusChangedNotification {
                thread_id: self.id.clone(),
                status: self.status(),
                state: Some(self.run_state()),
            },
        );
    }

    /// Close every open server request (interrupt, unload, shutdown): approvals are denied and
    /// client tool calls fail.
    fn close_all_requests(&self) {
        let pending: Vec<(RequestId, PendingRequest)> = lock(&self.state).pending.drain().collect();
        if let Some(server) = self.server() {
            let mut state = lock(&server.state);
            for (id, _) in &pending {
                state.requests.remove(id);
            }
        }
        for (id, request) in pending {
            request.answer.close();
            self.notify(
                methods::SERVER_REQUEST_RESOLVED,
                &proto::ServerRequestResolvedNotification {
                    thread_id: self.id.clone(),
                    request_id: id,
                },
            );
        }
    }

    // --- session events → notifications -------------------------------

    fn on_event(&self, event: &AgentSessionEvent) {
        let AgentSessionEvent::Agent(event) = event else {
            return;
        };
        match event {
            AgentEvent::MessageUpdate {
                assistant_message_event,
                ..
            } => {
                if let AssistantMessageEvent::TextDelta { delta, .. } =
                    assistant_message_event.as_ref()
                {
                    self.on_text_delta(delta);
                }
            }
            AgentEvent::MessageEnd {
                message: AgentMessage::Assistant(message),
            } => {
                let mut thinking = Vec::new();
                let mut text = String::new();
                for block in &message.content {
                    match block {
                        Content::Thinking(t) if !t.thinking.is_empty() => {
                            thinking.push(t.thinking.clone())
                        }
                        Content::Text(t) => text.push_str(&t.text),
                        _ => {}
                    }
                }
                if !thinking.is_empty() {
                    let item = ThreadItem::Reasoning {
                        id: new_id(),
                        summary: vec![],
                        content: thinking,
                    };
                    self.start_item(item.clone());
                    self.complete_item(item);
                }
                let streamed = self.with_turn(|t| t.message_item.take()).flatten();
                if !text.is_empty() || streamed.is_some() {
                    let id = match streamed {
                        Some(id) => id,
                        None => {
                            let id = new_id();
                            self.start_item(ThreadItem::AgentMessage {
                                id: id.clone(),
                                text: String::new(),
                            });
                            id
                        }
                    };
                    self.complete_item(ThreadItem::AgentMessage { id, text });
                }
                // Only the last message counts: one after an error means that a retry got through.
                let error = matches!(message.stop_reason, StopReason::Error).then(|| {
                    message
                        .error_message
                        .clone()
                        .unwrap_or_else(|| "model error".into())
                });
                self.with_turn(|t| t.error = error);
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
                origin,
                render,
            } => {
                self.with_turn(|t| {
                    t.tools.insert(
                        tool_call_id.clone(),
                        PendingTool {
                            name: tool_name.clone(),
                            args: args.clone(),
                            origin: origin.clone(),
                            render: render.clone(),
                        },
                    )
                });
                let cwd = self.session.cwd().to_string_lossy().into_owned();
                self.start_item(items::tool_item_started(
                    tool_call_id,
                    tool_name,
                    args,
                    &cwd,
                    ToolMeta {
                        origin: origin.as_ref(),
                        render: render.as_deref(),
                    },
                ));
            }
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
            } => {
                let (pending, declined) = self
                    .with_turn(|t| {
                        (
                            t.tools.remove(tool_call_id),
                            t.declined.remove(tool_call_id),
                        )
                    })
                    .unwrap_or((None, false));
                let (args, origin, render) = match pending {
                    Some(p) => (p.args, p.origin, p.render),
                    None => (Value::Null, None, None),
                };
                let cwd = self.session.cwd().to_string_lossy().into_owned();
                if !declined && !*is_error {
                    self.on_tool_success(tool_name, origin.as_ref(), &args, &cwd);
                }
                let outcome = if declined {
                    ToolOutcome::Declined
                } else {
                    ToolOutcome::Done {
                        result,
                        is_error: *is_error,
                    }
                };
                self.complete_item(items::tool_item_completed(
                    tool_call_id,
                    tool_name,
                    &args,
                    &cwd,
                    outcome,
                    ToolMeta {
                        origin: origin.as_ref(),
                        render: render.as_deref(),
                    },
                ));
            }
            AgentEvent::AgentEnd { messages } => {
                let aborted = messages.iter().rev().find_map(|m| match m {
                    AgentMessage::Assistant(a) => {
                        Some(matches!(a.stop_reason, StopReason::Aborted))
                    }
                    _ => None,
                });
                if aborted == Some(true) {
                    self.with_turn(|t| t.interrupted = true);
                }
            }
            _ => {}
        }
    }

    /// What a successful tool call means beyond its item: a `TodoWrite` sends the new plan,
    /// and a `Write` or `Edit` adds its file to the turn's result files.
    fn on_tool_success(&self, tool: &str, origin: Option<&ToolOrigin>, args: &Value, cwd: &str) {
        if let Some(path) = items::written_path(tool, origin, args, cwd) {
            self.with_turn(|t| items::note_written(&mut t.written, path));
        }
        let Some(plan) = items::plan_of(tool, origin, args) else {
            return;
        };
        let Some(turn_id) = self.with_turn(|t| {
            t.plan = Some(plan.clone());
            t.id.clone()
        }) else {
            return;
        };
        self.notify(
            methods::TURN_PLAN_UPDATED,
            &proto::TurnPlanUpdatedNotification {
                thread_id: self.id.clone(),
                turn_id,
                explanation: None,
                plan,
            },
        );
    }

    /// The `turn/plan/updated` messages a client that resumes the thread gets: the last plan
    /// of each of the most recent [`items::KEPT_PLANS`] turns that set one, oldest first. A
    /// finished turn's plan is rebuilt from the saved session under the turn id `thread.turns`
    /// gives it; the running turn's is its latest plan, under its own id.
    fn plan_messages(&self) -> Vec<Value> {
        let messages = self.session.messages();
        let mut plans = items::plans_from_messages(&messages);
        {
            let state = lock(&self.state);
            if let Some(turn) = &state.turn {
                // As in `to_thread`: the last rebuilt turn is the running one.
                let last = items::last_turn_id(&messages);
                plans.retain(|(id, _)| Some(id) != last.as_ref());
                if let Some(plan) = &turn.plan {
                    // A steer splits the running turn in the saved session: the plan written
                    // before it is the running turn's own, so it is not sent twice.
                    if plans.last().is_some_and(|(_, p)| p == plan) {
                        plans.pop();
                    }
                    plans.push((turn.id.clone(), plan.clone()));
                }
            }
        }
        let skip = plans.len().saturating_sub(items::KEPT_PLANS);
        plans
            .into_iter()
            .skip(skip)
            .map(|(turn_id, plan)| {
                proto::notification(
                    methods::TURN_PLAN_UPDATED,
                    &proto::TurnPlanUpdatedNotification {
                        thread_id: self.id.clone(),
                        turn_id,
                        explanation: None,
                        plan,
                    },
                )
            })
            .collect()
    }

    fn with_turn<R>(&self, f: impl FnOnce(&mut ActiveTurn) -> R) -> Option<R> {
        lock(&self.state).turn.as_mut().map(f)
    }

    fn turn_id(&self) -> Option<String> {
        lock(&self.state).turn.as_ref().map(|t| t.id.clone())
    }

    fn on_text_delta(&self, delta: &str) {
        let Some(turn_id) = self.turn_id() else {
            return;
        };
        let (item_id, is_new) = match self.with_turn(|t| match &t.message_item {
            Some(id) => (id.clone(), false),
            None => {
                let id = new_id();
                t.message_item = Some(id.clone());
                (id, true)
            }
        }) {
            Some(v) => v,
            None => return,
        };
        if is_new {
            self.start_item(ThreadItem::AgentMessage {
                id: item_id.clone(),
                text: String::new(),
            });
        }
        self.notify(
            methods::AGENT_MESSAGE_DELTA,
            &proto::AgentMessageDeltaNotification {
                thread_id: self.id.clone(),
                turn_id,
                item_id,
                delta: delta.to_string(),
            },
        );
    }

    fn start_item(&self, item: ThreadItem) {
        let Some(turn_id) = self.turn_id() else {
            return;
        };
        self.notify(
            methods::ITEM_STARTED,
            &proto::ItemStartedNotification {
                item,
                thread_id: self.id.clone(),
                turn_id,
                started_at_ms: now_ms(),
            },
        );
    }

    fn complete_item(&self, item: ThreadItem) {
        let Some(turn_id) = self.with_turn(|t| {
            t.items.push(item.clone());
            t.id.clone()
        }) else {
            return;
        };
        self.notify(
            methods::ITEM_COMPLETED,
            &proto::ItemCompletedNotification {
                item,
                thread_id: self.id.clone(),
                turn_id,
                completed_at_ms: now_ms(),
            },
        );
    }

    /// End the active turn and send `turn/completed`.
    fn finish_turn(&self, failure: Option<String>) {
        // How its subagents ended: an update that was still due would come after the turn.
        self.update_subagents();
        // The files the turn wrote, whatever its outcome, before it closes.
        let files = self
            .with_turn(|t| items::result_file_items(&t.id, &t.written))
            .unwrap_or_default();
        for item in files {
            self.start_item(item.clone());
            self.complete_item(item);
        }
        let Some(turn) = lock(&self.state).turn.take() else {
            return;
        };
        // Approvals can't outlive their turn.
        self.close_all_requests();
        let error = failure.or(turn.error);
        let status = if turn.interrupted || turn.cancel_requested {
            TurnStatus::Interrupted
        } else if error.is_some() {
            TurnStatus::Failed
        } else {
            TurnStatus::Completed
        };
        lock(&self.state).last_turn = Some(status);
        let turn_error = error.map(|message| TurnError {
            message,
            additional_details: None,
        });
        if status == TurnStatus::Failed {
            if let Some(error) = &turn_error {
                self.notify(
                    methods::ERROR,
                    &proto::ErrorNotification {
                        error: error.clone(),
                        will_retry: false,
                        thread_id: self.id.clone(),
                        turn_id: turn.id.clone(),
                    },
                );
            }
        }
        let completed_ms = now_ms();
        self.notify(
            methods::TURN_COMPLETED,
            &proto::TurnCompletedNotification {
                thread_id: self.id.clone(),
                turn: Turn {
                    id: turn.id,
                    items: turn.items,
                    status,
                    error: turn_error,
                    started_at: Some(turn.started_ms / 1000),
                    completed_at: Some(completed_ms / 1000),
                    duration_ms: Some(completed_ms - turn.started_ms),
                },
            },
        );
        self.notify_status();
        if let Some(server) = self.server() {
            server.unload_if_unused(&self.id);
        }
    }

    // --- approvals ------------------------------------------------------

    /// Ask every subscriber; block until one answers, the turn ends, or the subagent that asks
    /// does. `asker` is set for a subagent's call; `grant` is what `acceptForSession` keeps.
    fn ask(
        &self,
        call: &AgentToolCall,
        asker: Option<&RelayRequest>,
        grant: Option<String>,
    ) -> ApprovalDecision {
        let Some(server) = self.server() else {
            return ApprovalDecision::Decline;
        };
        let Some(turn_id) = self.turn_id() else {
            return ApprovalDecision::Decline;
        };
        let request_id = RequestId::Integer(server.next_request.fetch_add(1, Ordering::SeqCst));
        let started_at_ms = now_ms();
        let cwd = self.session.cwd().to_string_lossy().into_owned();
        let subagent = asker.map(asking_subagent);
        let page = match asker {
            Some(asker) => asker.page.clone(),
            None => browser_page(&self.id, &call.origin, &call.arguments),
        };
        let message = match items::tool_kind(&call.name, Some(&call.origin)) {
            items::ToolKind::FileChange => proto::request(
                request_id.clone(),
                methods::FILE_CHANGE_REQUEST_APPROVAL,
                &proto::FileChangeRequestApprovalParams {
                    thread_id: self.id.clone(),
                    turn_id,
                    item_id: call.id.clone(),
                    started_at_ms,
                    reason: Some(format!(
                        "Allow: {}",
                        hoocode_code_permissions::describe_tool(&call.name, &call.arguments)
                    )),
                    grant_root: None,
                    subagent,
                },
            ),
            kind => proto::request(
                request_id.clone(),
                methods::COMMAND_EXECUTION_REQUEST_APPROVAL,
                &proto::CommandExecutionRequestApprovalParams {
                    thread_id: self.id.clone(),
                    turn_id,
                    item_id: call.id.clone(),
                    started_at_ms,
                    command: Some(if kind == items::ToolKind::Command {
                        call.arguments
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    } else {
                        hoocode_code_permissions::describe_tool(&call.name, &call.arguments)
                    }),
                    cwd: Some(cwd),
                    reason: (kind == items::ToolKind::Dynamic)
                        .then(|| format!("hoocode tool `{}`", call.name)),
                    subagent,
                    page,
                },
            ),
        };
        let (tx, mut rx) = oneshot::channel();
        let subscribers: Vec<ConnectionId> = {
            let mut state = lock(&self.state);
            // Checked under the same lock interrupt takes to deny approvals,
            // so a call can't slip in after the interrupt and ask again.
            if state.turn.as_ref().is_none_or(ActiveTurn::stopping) {
                return ApprovalDecision::Decline;
            }
            // Another call's "for this session" may have come since `grant` was looked up.
            if grant
                .as_ref()
                .is_some_and(|grant| state.session_grants.contains(grant))
            {
                return ApprovalDecision::Accept;
            }
            state.pending.insert(
                request_id.clone(),
                PendingRequest {
                    message: message.clone(),
                    answer: Answer::Approval(tx),
                    grant,
                    asker: asker.and_then(|asker| asker.run.clone()),
                },
            );
            state.subscribers.iter().copied().collect()
        };
        lock(&server.state)
            .requests
            .insert(request_id.clone(), self.id.clone());
        self.notify_status();
        server.send_to(&subscribers, &message, None);
        if asker.is_some() {
            self.update_subagents();
        }
        let runtime = server.runtime.clone();
        drop(server);

        let decision = tokio::task::block_in_place(|| match asker {
            None => rx.blocking_recv().ok(),
            Some(asker) => loop {
                match runtime.block_on(async { tokio::time::timeout(ASKER_POLL, &mut rx).await }) {
                    Ok(answer) => break answer.ok(),
                    Err(_) if asker.cancelled.load(Ordering::SeqCst) => break None,
                    Err(_) => {}
                }
            },
        });
        // The subagent ended while it waited: the question leaves the clients' screens.
        self.take_back(&request_id);
        self.notify_status();
        if asker.is_some() {
            self.update_subagents();
        }
        decision.unwrap_or(ApprovalDecision::Decline)
    }

    /// Withdraws server request `id` if it is still open, so a late answer is ignored.
    fn take_back(&self, id: &RequestId) {
        if lock(&self.state).pending.remove(id).is_none() {
            return;
        }
        if let Some(server) = self.server() {
            lock(&server.state).requests.remove(id);
        }
        self.notify_resolved(id);
    }

    fn notify_resolved(&self, id: &RequestId) {
        self.notify(
            methods::SERVER_REQUEST_RESOLVED,
            &proto::ServerRequestResolvedNotification {
                thread_id: self.id.clone(),
                request_id: id.clone(),
            },
        );
    }

    /// The person allowed every call of `grant` in this thread: the open requests it covers,
    /// of other subagents mostly, run without asking once more.
    fn accept_waiting(&self, grant: &str) {
        let covered: Vec<(RequestId, PendingRequest)> = {
            let mut state = lock(&self.state);
            let ids: Vec<RequestId> = state
                .pending
                .iter()
                .filter(|(_, request)| request.grant.as_deref() == Some(grant))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| state.pending.remove_entry(&id))
                .collect()
        };
        for (id, request) in covered {
            if let Some(server) = self.server() {
                lock(&server.state).requests.remove(&id);
            }
            if let Answer::Approval(tx) = request.answer {
                let _ = tx.send(ApprovalDecision::Accept);
            }
            self.notify_resolved(&id);
        }
    }

    // --- subagents ------------------------------------------------------

    /// Tells the clients how the running turn's subagents stand, if that changed.
    fn update_subagents(&self) {
        let Some(server) = self.server() else { return };
        let Some(file) = self.session.session_file() else {
            return;
        };
        let Some(since) = self.with_turn(|t| t.started_ms) else {
            return;
        };
        // Read, kept and sent under one lock, so two updates cannot swap places.
        let _in_order = lock(&self.telling_subagents);
        let mut now = server.factory.subagents(&file, since);
        // Who waits for the person is known here: the agents above only pass the question on.
        {
            let state = lock(&self.state);
            let asking = |id: &str| {
                state
                    .pending
                    .values()
                    .any(|p| p.asker.as_deref() == Some(id))
            };
            for agent in now.iter_mut() {
                if agent.state == RunState::Running && asking(&agent.id) {
                    agent.state = RunState::Waiting;
                }
            }
        }
        let changed = self.with_turn(|t| {
            (t.started_ms == since && t.subagents != now).then(|| {
                t.subagents = now.clone();
                t.id.clone()
            })
        });
        if let Some(Some(turn_id)) = changed {
            self.notify(
                methods::TURN_SUBAGENTS_UPDATED,
                &self.subagents_message(turn_id, now),
            );
        }
    }

    fn subagents_message(
        &self,
        turn_id: String,
        subagents: Vec<proto::Subagent>,
    ) -> proto::TurnSubagentsUpdatedNotification {
        proto::TurnSubagentsUpdatedNotification {
            thread_id: self.id.clone(),
            turn_id,
            subagents,
        }
    }

    /// The running turn's subagents, for a client that just joined.
    fn open_subagents_message(&self) -> Option<Value> {
        let (turn_id, subagents) = self.with_turn(|t| (t.id.clone(), t.subagents.clone()))?;
        (!subagents.is_empty()).then(|| {
            proto::notification(
                methods::TURN_SUBAGENTS_UPDATED,
                &self.subagents_message(turn_id, subagents),
            )
        })
    }

    /// A client answered server request `id` (`None`: an error reply). First answer wins.
    fn answer(&self, id: &RequestId, result: Option<Value>) {
        let Some(request) = lock(&self.state).pending.remove(id) else {
            return;
        };
        match request.answer {
            Answer::Approval(tx) => {
                let decision = result
                    .and_then(|r| serde_json::from_value::<ApprovalResponse>(r).ok())
                    .map(|r| r.decision)
                    .unwrap_or(ApprovalDecision::Decline);
                let _ = tx.send(decision);
            }
            Answer::ToolCall(tx) | Answer::UserInput(tx) => {
                let _ = tx.send(result);
            }
        }
        self.notify_resolved(id);
    }

    fn pending_request_messages(&self) -> Vec<Value> {
        lock(&self.state)
            .pending
            .values()
            .map(|p| p.message.clone())
            .collect()
    }

    // --- client tools and questions ---------------------------------------

    /// Send server request `message` to every subscriber and block until one answers (its raw
    /// `result`), or the turn stops, the request is closed or `signal` aborts (`None`).
    fn request_and_wait(
        &self,
        request_id: RequestId,
        message: Value,
        answer: fn(oneshot::Sender<Option<Value>>) -> Answer,
        signal: Option<AbortSignal>,
    ) -> Option<Value> {
        let server = self.server()?;
        let (tx, rx) = oneshot::channel();
        let subscribers: Vec<ConnectionId> = {
            let mut state = lock(&self.state);
            // Same lock as interrupt: a request can't start after the turn was stopped.
            if state.turn.as_ref().is_none_or(ActiveTurn::stopping) {
                return None;
            }
            state.pending.insert(
                request_id.clone(),
                PendingRequest {
                    message: message.clone(),
                    answer: answer(tx),
                    grant: None,
                    asker: None,
                },
            );
            state.subscribers.iter().copied().collect()
        };
        lock(&server.state)
            .requests
            .insert(request_id.clone(), self.id.clone());
        self.notify_status();
        server.send_to(&subscribers, &message, None);
        let runtime = server.runtime.clone();
        drop(server);

        let result = tokio::task::block_in_place(|| {
            runtime.block_on(async {
                match signal {
                    Some(signal) => tokio::select! {
                        result = rx => result.ok().flatten(),
                        _ = signal.cancelled() => None,
                    },
                    None => rx.await.ok().flatten(),
                }
            })
        });
        // Aborted: take the request back so a late answer is ignored.
        self.take_back(&request_id);
        self.notify_status();
        result
    }

    /// Put `AskUserQuestion`'s questions to the thread's clients. `None`: skipped, refused or
    /// stopped.
    fn ask_user(
        &self,
        questions: &[AskQuestion],
        signal: Option<AbortSignal>,
    ) -> Option<Vec<Option<String>>> {
        let server = self.server()?;
        let turn_id = self.turn_id()?;
        // The tool's host is not given the call id: take the open AskUserQuestion call not yet
        // asked.
        let item_id = self
            .with_turn(|t| {
                let id = t
                    .tools
                    .iter()
                    .filter(|(id, tool)| tool.name == ASK_TOOL && !t.asked.contains(*id))
                    .map(|(id, _)| id.clone())
                    .min()?;
                t.asked.insert(id.clone());
                Some(id)
            })
            .flatten()
            .unwrap_or_default();
        let request_id = RequestId::Integer(server.next_request.fetch_add(1, Ordering::SeqCst));
        drop(server);
        let message = proto::request(
            request_id.clone(),
            methods::TOOL_REQUEST_USER_INPUT,
            &proto::ToolRequestUserInputParams {
                thread_id: self.id.clone(),
                turn_id,
                item_id,
                questions: questions
                    .iter()
                    .enumerate()
                    .map(user_input_question)
                    .collect(),
                is_blocking: true,
                auto_resolution_ms: None,
            },
        );
        let result = self.request_and_wait(request_id, message, Answer::UserInput, signal)?;
        let response: proto::ToolRequestUserInputResponse = serde_json::from_value(result).ok()?;
        if response.answers.is_empty() {
            return None;
        }
        Some(
            (0..questions.len())
                .map(|i| {
                    response
                        .answers
                        .get(&format!("q{i}"))
                        .and_then(|a| a.answers.first().cloned())
                })
                .collect(),
        )
    }

    /// Send a call of the client tool `tool` to every subscriber; block until one answers, the
    /// turn stops or the call is aborted.
    fn call_client_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
        signal: Option<AbortSignal>,
    ) -> Result<AgentToolResult, ToolError> {
        let not_run = || -> ToolError { format!("the client did not run {tool}").into() };
        let server = self.server().ok_or_else(not_run)?;
        let turn_id = self.turn_id().ok_or_else(not_run)?;
        let request_id = RequestId::Integer(server.next_request.fetch_add(1, Ordering::SeqCst));
        let message = proto::request(
            request_id.clone(),
            methods::DYNAMIC_TOOL_CALL,
            &proto::DynamicToolCallParams {
                thread_id: self.id.clone(),
                turn_id,
                call_id: call_id.to_string(),
                namespace: None,
                tool: tool.to_string(),
                arguments,
            },
        );
        drop(server);
        let Some(result) = self.request_and_wait(request_id, message, Answer::ToolCall, signal)
        else {
            return Err(not_run());
        };
        let response: proto::DynamicToolCallResponse = serde_json::from_value(result)
            .map_err(|e| -> ToolError { format!("invalid answer for {tool}: {e}").into() })?;
        let content = client_tool_content(response.content_items);
        if response.success {
            Ok(AgentToolResult {
                content,
                details: Value::Object(Default::default()),
                terminate: false,
            })
        } else {
            let text = items::content_text(&content);
            Err(if text.is_empty() {
                format!("{tool} failed").into()
            } else {
                text.into()
            })
        }
    }

    fn to_thread(&self, include_turns: bool) -> Thread {
        let messages = self.session.messages();
        let cwd = self.session.cwd().to_string_lossy().into_owned();
        let model = self.session.model();
        let created = lock(&self.state).created;
        let mut turns = if include_turns {
            items::turns_from_messages(&messages, &cwd)
        } else {
            vec![]
        };
        // A running turn's id must match what clients were told. Its result files are sent
        // when it ends.
        if include_turns {
            if let Some(active) = &lock(&self.state).turn {
                if let Some(last) = turns.last_mut() {
                    last.id = active.id.clone();
                    last.status = TurnStatus::InProgress;
                    last.completed_at = None;
                    last.items
                        .retain(|i| !matches!(i, ThreadItem::ResultFile { .. }));
                }
            }
        }
        Thread {
            id: self.id.clone(),
            session_id: self.id.clone(),
            preview: items::preview(&messages),
            ephemeral: false,
            model_provider: model
                .as_ref()
                .map(|m| m.provider.clone())
                .unwrap_or_default(),
            cwd,
            cli_version: self
                .server()
                .map(|s| s.config.version.clone())
                .unwrap_or_default(),
            source: "appServer".into(),
            status: self.status(),
            state: Some(self.run_state()),
            created_at: created,
            updated_at: now_ms() / 1000,
            turns: std::mem::take(&mut turns),
            path: self
                .session
                .session_file()
                .map(|p| p.to_string_lossy().into_owned()),
            name: self.session.session_name(),
            model: model.map(|m| m.id),
            project_id: None,
        }
    }
}

/// The session-grant key of a call: its name and origin, so a grant covers one tool only.
fn grant_key(call: &AgentToolCall) -> String {
    format!(
        "{}\u{1f}{}",
        serde_json::to_string(&call.origin).unwrap_or_default(),
        call.name
    )
}

/// The name of the tool whose questions go out as `item/tool/requestUserInput`.
const ASK_TOOL: &str = "AskUserQuestion";

/// The name of the built-in image tool. Only the built-in tool of this name is an image call.
const IMAGE_TOOL: &str = "Image";

/// Whether `call` is the built-in `Image` tool (an MCP or plugin tool with that name is not).
fn is_image_call(call: &AgentToolCall) -> bool {
    call.origin == ToolOrigin::BuiltIn && call.name == IMAGE_TOOL
}

/// Whether `call` is the built-in `Video` tool.
fn is_video_call(call: &AgentToolCall) -> bool {
    call.origin == ToolOrigin::BuiltIn && call.name == "Video"
}

/// One `AskUserQuestion` question on the wire. The detail joins the question text, since the wire
/// has no field for it.
fn user_input_question((i, q): (usize, &AskQuestion)) -> proto::UserInputQuestion {
    let question = match &q.detail {
        Some(detail) if !detail.is_empty() => format!("{}\n\n{detail}", q.question),
        _ => q.question.clone(),
    };
    proto::UserInputQuestion {
        id: format!("q{i}"),
        header: q.short.clone().unwrap_or_else(|| q.question.clone()),
        question,
        is_other: q.allow_custom,
        is_secret: false,
        options: (!q.options.is_empty()).then(|| {
            q.options
                .iter()
                .map(|o| proto::UserInputOption {
                    label: o.label.clone(),
                    description: o.description.clone().unwrap_or_default(),
                    recommended: o.recommended,
                })
                .collect()
        }),
    }
}

/// The `AskUserQuestion` host the server installs in every session: questions go to the thread's
/// clients.
struct ServerAsk {
    thread: Mutex<Weak<LoadedThread>>,
}

impl AskOptionsHost for ServerAsk {
    fn has_ui(&self) -> bool {
        lock(&self.thread)
            .upgrade()
            .is_some_and(|t| t.can_ask_user())
    }

    fn ask_options(
        &self,
        questions: &[AskQuestion],
        signal: Option<AbortSignal>,
    ) -> Option<Vec<Option<String>>> {
        let thread = lock(&self.thread).upgrade()?;
        thread.ask_user(questions, signal)
    }
}

/// A client tool's result as content blocks: text as text, a `data:` image as an image, any other
/// image URL as text. Kinds hoocode doesn't know are dropped.
fn client_tool_content(items: Vec<proto::DynamicToolContentItem>) -> Vec<Content> {
    items
        .into_iter()
        .filter_map(|item| match item {
            proto::DynamicToolContentItem::InputText { text } => Some(Content::text(text)),
            proto::DynamicToolContentItem::InputImage { image_url } => {
                Some(match parse_data_url(&image_url) {
                    Some((media_type, data)) => Content::Image(ImageContent { data, media_type }),
                    None => Content::text(image_url),
                })
            }
            proto::DynamicToolContentItem::Unknown => None,
        })
        .collect()
}

/// `data:<mime>;base64,<data>` → `(mime, data)`.
fn parse_data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta.strip_suffix(";base64")?;
    (!media_type.is_empty()).then(|| (media_type.to_string(), data.to_string()))
}

/// The tool definitions a client's `dynamicTools` stand for. Each call goes back to the thread's
/// clients as `item/tool/call`.
fn client_tool_definitions(
    specs: Vec<proto::DynamicToolSpec>,
    client: &str,
    thread: &Arc<LoadedThread>,
) -> Vec<ToolDefinition> {
    specs
        .into_iter()
        .map(|spec| {
            let weak = Arc::downgrade(thread);
            let name = spec.name.clone();
            ToolDefinition {
                origin: ToolOrigin::Client {
                    client: client.to_string(),
                },
                render: None,
                label: spec.name.clone(),
                description: spec.description,
                prompt_snippet: None,
                prompt_guidelines: vec![],
                parameters: spec.input_schema,
                prepare_arguments: None,
                execution_mode: None,
                background: false,
                background_when: None,
                background_placeholder: None,
                ordered_start: false,
                abort_grace: None,
                preflight: None,
                name: spec.name,
                execute: Arc::new(move |call_id, arguments, signal, _update, _ctx| {
                    let thread = weak
                        .upgrade()
                        .ok_or_else(|| -> ToolError { "the thread was closed".into() })?;
                    thread.call_client_tool(&call_id, &name, arguments, signal)
                }),
            }
        })
        .collect()
}

/// The permission gate the server installs in every session: hoocode's policy
/// decides whether to ask; asking goes to the thread's clients.
struct ServerGate {
    cwd: PathBuf,
    thread: Mutex<Weak<LoadedThread>>,
}

impl ServerGate {
    /// A built-in Write or Edit of hoocode's own project config, which a person always decides.
    fn is_config_write(&self, call: &AgentToolCall) -> bool {
        let path = mutation_path(&call.arguments).unwrap_or_default();
        call.origin == ToolOrigin::BuiltIn
            && (call.name == "Write" || call.name == "Edit")
            && is_project_config_file(&self.cwd, &path)
    }

    /// The thread's sandbox rule for `call`: `Some(reason)` blocks it. File tools and Image (it
    /// writes a file) are limited; shell commands are not sandboxed.
    fn sandbox_block(&self, sandbox: proto::SandboxMode, call: &AgentToolCall) -> Option<String> {
        let builtin = call.origin == ToolOrigin::BuiltIn;
        let file_tool = builtin && (call.name == "Write" || call.name == "Edit");
        match sandbox {
            proto::SandboxMode::DangerFullAccess => None,
            proto::SandboxMode::ReadOnly => {
                // A native plugin tool that acts writes the way Write and Edit do.
                let acts = matches!(
                    native_hint_for_origin(&call.origin),
                    Some(NativeToolHint::Act | NativeToolHint::Dangerous)
                );
                (file_tool || acts || is_image_call(call) || is_video_call(call)).then(|| {
                    format!(
                        "Tool \"{}\" is blocked: this thread's sandbox is read-only.",
                        call.name
                    )
                })
            }
            proto::SandboxMode::WorkspaceWrite => {
                let path = mutation_path(&call.arguments).unwrap_or_default();
                (file_tool && !writes_inside(&self.cwd, &path)).then(|| {
                    format!(
                        "Tool \"{}\" is blocked: this thread's sandbox only allows writes inside {} (attempted: {path}).",
                        call.name,
                        self.cwd.display()
                    )
                })
            }
        }
    }
}

impl PermissionGate for ServerGate {
    fn request(&self, call: &AgentToolCall) -> PermissionDecision {
        self.decide(call, None)
    }
}

impl ServerGate {
    /// The thread's answer to `call`: its own agent's, or with `asker` a subagent's, which gets
    /// the same policy, sandbox and grants.
    fn decide(&self, call: &AgentToolCall, asker: Option<&RelayRequest>) -> PermissionDecision {
        let thread = lock(&self.thread).upgrade();
        let policy = thread
            .as_ref()
            .map(|t| lock(&t.state).policy)
            .unwrap_or_default();
        drop(thread);
        if let Some(reason) = self.sandbox_block(policy.sandbox, call) {
            return PermissionDecision::Deny { reason };
        }
        let config = hoocode_code_modes::config::read_merged_config(&self.cwd);
        let mode =
            hoocode_code_modes::config::active_mode(&config).unwrap_or_else(|| "build".into());
        let verdict = evaluate(
            &config,
            &self.cwd,
            &call.name,
            &call.origin,
            &call.arguments,
            ApprovalChannel::Ui,
        );
        let verdict = match (policy.approval, verdict) {
            // `untrusted`: every tool that can act asks, even what the mode lets run.
            (proto::ApprovalPolicy::Untrusted, Verdict::Allow)
                if is_approval_tool(&call.name, &call.origin) =>
            {
                Verdict::Prompt
            }
            // `never`, Image and Video: a person decides them, so nobody can here. They are
            // blocked unless `auto_allow` names them (then `evaluate` allowed the call and it
            // never reaches this arm).
            (proto::ApprovalPolicy::Never, Verdict::Prompt)
                if is_image_call(call) || is_video_call(call) =>
            {
                Verdict::Block(format!(
                    "Tool \"{}\" needs approval, and this thread's approval policy is never, so nobody can approve it. Add it to auto_allow for mode \"{mode}\" in hoo-config.json to allow it.",
                    call.name
                ))
            }
            // `never`: nobody is asked. A change to hoocode's own project config still needs a
            // person, so it is blocked; anything else the mode would ask about runs.
            (proto::ApprovalPolicy::Never, Verdict::Prompt) => {
                if self.is_config_write(call) {
                    Verdict::Block(format!(
                        "Tool \"{}\" may not change hoocode's project config: this thread's approval policy is never, so nobody can approve it.",
                        call.name
                    ))
                } else {
                    Verdict::Allow
                }
            }
            (_, verdict) => verdict,
        };
        match verdict {
            Verdict::Allow => PermissionDecision::Grant,
            Verdict::Block(reason) => PermissionDecision::Deny { reason },
            // Ui never parks: a `Ui` gate answers every call that needs approval.
            Verdict::Park => deny(),
            Verdict::Prompt => {
                let Some(thread) = lock(&self.thread).upgrade() else {
                    return deny();
                };
                // Image's "Always" is per mode, as in the TUI: the mode is part of its grant.
                let grant = if is_image_call(call) {
                    format!("{}\u{1f}{mode}", grant_key(call))
                } else {
                    grant_key(call)
                };
                let once = policy.approval == proto::ApprovalPolicy::OnFirstRequest;
                // Every video create asks, and so does every change to hoocode's own project
                // config: no grant covers one.
                let grant = (!is_video_call(call) && !self.is_config_write(call)).then_some(grant);
                {
                    let state = lock(&thread.state);
                    if grant
                        .as_ref()
                        .is_some_and(|g| state.session_grants.contains(g))
                    {
                        return PermissionDecision::Grant;
                    }
                    // `on-first-request`: after one yes, the thread runs what the mode would ask
                    // about, except a change to hoocode's own project config and Image.
                    if once
                        && state.accepted_once
                        && !self.is_config_write(call)
                        && !is_image_call(call)
                        && !is_video_call(call)
                    {
                        return PermissionDecision::Grant;
                    }
                }
                match thread.ask(call, asker, grant.clone()) {
                    ApprovalDecision::Accept | ApprovalDecision::AcceptWithAmendment => {
                        if once {
                            lock(&thread.state).accepted_once = true;
                        }
                        PermissionDecision::Grant
                    }
                    ApprovalDecision::AcceptForSession => {
                        {
                            let mut state = lock(&thread.state);
                            state.session_grants.extend(grant.clone());
                            if once {
                                state.accepted_once = true;
                            }
                        }
                        if let Some(grant) = grant {
                            thread.accept_waiting(&grant);
                        }
                        PermissionDecision::Grant
                    }
                    // A subagent's declined call is no item of this thread: its `Agent` call
                    // goes on.
                    ApprovalDecision::Decline => {
                        if asker.is_none() {
                            thread.with_turn(|t| t.declined.insert(call.id.clone()));
                        }
                        deny()
                    }
                    ApprovalDecision::Cancel => {
                        thread.with_turn(|t| {
                            if asker.is_none() {
                                t.declined.insert(call.id.clone());
                            }
                            t.cancel_requested = true;
                        });
                        thread.close_all_requests();
                        let session = thread.session.clone();
                        if let Some(server) = thread.server() {
                            server.runtime.spawn(async move { session.abort().await });
                        }
                        deny()
                    }
                }
            }
        }
    }
}

/// Who asks, for the person who answers.
fn asking_subagent(asker: &RelayRequest) -> proto::AskingSubagent {
    let path = asker.agents();
    proto::AskingSubagent {
        id: asker.run.clone().unwrap_or_default(),
        name: path.last().cloned().unwrap_or_default(),
        task: asker.task.clone(),
        depth: path.len() as u32,
        path,
    }
}

/// How often a waiting request looks whether the subagent that asks is still there.
const ASKER_POLL: Duration = Duration::from_millis(200);

/// Why a subagent's call is denied when its session has no thread here.
const NO_THREAD: &str = "Tool needs approval, but the session that started this subagent is no longer open, so nobody can be asked.";

/// Decides the gated calls that subagents ask about, as the thread that started them would
/// decide its own: the same policy, sandbox, grants and clients. One server holds many threads,
/// and the request names the session it came from.
struct ServerRelay {
    server: Weak<Inner>,
}

impl ClearanceRelay for ServerRelay {
    fn ask(&self, request: &RelayRequest) -> Option<String> {
        let thread = self
            .server
            .upgrade()
            .zip(request.session.as_deref())
            .and_then(|(server, file)| server.thread_of_session(file));
        let Some(thread) = thread else {
            return Some(NO_THREAD.into());
        };
        let gate = ServerGate {
            cwd: thread.session.cwd().to_path_buf(),
            thread: Mutex::new(Arc::downgrade(&thread)),
        };
        let call = AgentToolCall {
            // The thread's own `Agent` call, which the clients know.
            id: request
                .call
                .clone()
                .or_else(|| request.run.clone())
                .unwrap_or_default(),
            name: request.tool.clone(),
            arguments: request.input.clone(),
            origin: request.origin.clone(),
        };
        match gate.decide(&call, Some(request)) {
            PermissionDecision::Grant | PermissionDecision::GrantAlways => None,
            PermissionDecision::Deny { reason } => Some(reason),
        }
    }
}

fn deny() -> PermissionDecision {
    PermissionDecision::Deny {
        reason: "Denied by permission gate".into(),
    }
}

// ---------------------------------------------------------------------------
// Server

impl AppServer {
    /// Must be called inside a multi-thread tokio runtime.
    pub fn new(config: ServerConfig, factory: Arc<dyn SessionFactory>) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                factory,
                state: Mutex::new(State::default()),
                next_connection: AtomicU64::new(1),
                next_request: AtomicI64::new(1),
                runtime: tokio::runtime::Handle::current(),
            }),
        }
    }

    /// Who decides the calls that the threads' subagents ask about. Install it with
    /// `hoocode_code_subagents::instance::set_clearance_relay`.
    pub fn clearance_relay(&self) -> Arc<dyn ClearanceRelay> {
        Arc::new(ServerRelay {
            server: Arc::downgrade(&self.inner),
        })
    }

    /// Something about a subagent changed: threads with a running turn tell their clients.
    pub fn subagents_changed(&self) {
        let threads: Vec<Arc<LoadedThread>> =
            lock(&self.inner.state).threads.values().cloned().collect();
        for thread in threads {
            thread.update_subagents();
        }
    }

    /// The transport-facing side.
    pub fn handler(&self) -> Arc<dyn MessageHandler> {
        Arc::new(self.clone())
    }

    /// Deny open approvals, stop running turns and answer their open tool calls.
    pub async fn shutdown(&self) {
        let threads: Vec<Arc<LoadedThread>> =
            lock(&self.inner.state).threads.values().cloned().collect();
        for thread in threads {
            thread.close_all_requests();
            if thread.session.is_streaming() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    thread.session.abort_for_shutdown(),
                )
                .await;
            }
            // Calls the abort could not settle in time get a result too.
            thread.session.close_unanswered_tool_calls();
            self.inner.factory.closed(&thread.session);
        }
    }
}

impl MessageHandler for AppServer {
    fn connect(&self) -> (ConnectionId, mpsc::UnboundedReceiver<Value>) {
        let id = self.inner.next_connection.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::unbounded_channel();
        let (requests, mut queue) = mpsc::unbounded_channel::<(RequestId, String, Option<Value>)>();
        lock(&self.inner.state).connections.insert(
            id,
            Connection {
                tx,
                requests,
                initialized: false,
                opt_out: HashSet::new(),
                client_name: String::new(),
                answers_questions: false,
            },
        );
        let inner = self.inner.clone();
        self.inner.runtime.spawn(async move {
            while let Some((request_id, method, params)) = queue.recv().await {
                let reply = inner.handle_request(id, &method, params).await;
                let mut after = Vec::new();
                let value = match reply {
                    Ok(result) => {
                        after = inner.after_response(&method, &result);
                        proto::response(request_id, &result)
                    }
                    Err((code, message)) => proto::error_response(Some(request_id), code, message),
                };
                inner.send_to(&[id], &value, None);
                for message in after {
                    inner.send_to(&[id], &message, None);
                }
            }
        });
        (id, rx)
    }

    fn receive(&self, connection: ConnectionId, message: Result<Value, String>) {
        let inner = self.inner.clone();
        let message = match message.and_then(Message::from_value) {
            Ok(m) => m,
            Err(e) => {
                inner.send_to(
                    &[connection],
                    &proto::error_response(None, proto::jsonrpc::PARSE_ERROR, e),
                    None,
                );
                return;
            }
        };
        match message {
            Message::Request { id, method, params } => {
                if let Some(conn) = lock(&inner.state).connections.get(&connection) {
                    let _ = conn.requests.send((id, method, params));
                }
            }
            Message::Notification { .. } => {}
            Message::Response { id, result } => inner.handle_answer(&id, Some(result)),
            Message::Error { id: Some(id), .. } => inner.handle_answer(&id, None),
            Message::Error { id: None, .. } => {}
        }
    }

    fn disconnect(&self, connection: ConnectionId) {
        let threads: Vec<Arc<LoadedThread>> = {
            let mut state = lock(&self.inner.state);
            state.connections.remove(&connection);
            state.threads.values().cloned().collect()
        };
        for thread in threads {
            let removed = lock(&thread.state).subscribers.remove(&connection);
            if removed {
                self.inner.unload_if_unused(&thread.id);
            }
        }
    }
}

impl Inner {
    fn send_to(&self, connections: &[ConnectionId], value: &Value, notification: Option<&str>) {
        let state = lock(&self.state);
        for id in connections {
            if let Some(conn) = state.connections.get(id) {
                if notification.is_some_and(|m| conn.opt_out.contains(m)) {
                    continue;
                }
                let _ = conn.tx.send(value.clone());
            }
        }
    }

    fn thread(&self, id: &str) -> Option<Arc<LoadedThread>> {
        lock(&self.state).threads.get(id).cloned()
    }

    /// The loaded thread whose session is saved in `file`.
    fn thread_of_session(&self, file: &Path) -> Option<Arc<LoadedThread>> {
        let threads: Vec<Arc<LoadedThread>> = lock(&self.state).threads.values().cloned().collect();
        threads
            .into_iter()
            .find(|t| t.session.session_file().as_deref() == Some(file))
    }

    /// Unload an idle thread nobody is subscribed to. Its session file stays.
    fn unload_if_unused(&self, id: &str) {
        let Some(thread) = self.thread(id) else {
            return;
        };
        {
            let state = lock(&thread.state);
            if !state.subscribers.is_empty() || state.turn.is_some() {
                return;
            }
        }
        lock(&self.state).threads.remove(id);
        thread.session.dispose();
        self.factory.closed(&thread.session);
    }

    fn handle_answer(&self, id: &RequestId, result: Option<Value>) {
        let Some(thread_id) = lock(&self.state).requests.remove(id) else {
            return;
        };
        if let Some(thread) = self.thread(&thread_id) {
            thread.answer(id, result);
        }
    }

    async fn handle_request(
        self: &Arc<Self>,
        connection: ConnectionId,
        method: &str,
        params: Option<Value>,
    ) -> ReplyResult {
        if method == methods::INITIALIZE {
            return self.initialize(connection, parse(params)?);
        }
        let initialized = lock(&self.state)
            .connections
            .get(&connection)
            .is_some_and(|c| c.initialized);
        if !initialized {
            return Err((INVALID_REQUEST, "Not initialized".into()));
        }
        match method {
            methods::THREAD_START => self.thread_start(connection, parse(params)?).await,
            methods::THREAD_RESUME => self.thread_resume(connection, parse(params)?).await,
            methods::THREAD_LIST => self.thread_list(parse(params)?),
            methods::THREAD_READ => self.thread_read(parse(params)?),
            methods::THREAD_UNSUBSCRIBE => self.thread_unsubscribe(connection, parse(params)?),
            methods::TURN_START => self.turn_start(parse(params)?).await,
            methods::TURN_STEER => self.turn_steer(parse(params)?),
            methods::TURN_INTERRUPT => self.turn_interrupt(parse(params)?).await,
            methods::ACCOUNT_READ => ok(proto::GetAccountResponse {
                account: None,
                requires_openai_auth: false,
            }),
            methods::MODEL_LIST => ok(self.model_list(parse(params)?)),
            methods::SKILLS_LIST => {
                let params: proto::SkillsListParams = parse(params)?;
                ok(proto::SkillsListResponse {
                    data: params
                        .cwds
                        .into_iter()
                        .map(|cwd| proto::SkillsListEntry {
                            cwd,
                            skills: vec![],
                            errors: vec![],
                        })
                        .collect(),
                })
            }
            methods::THREAD_LOADED_LIST => {
                let mut data: Vec<String> = lock(&self.state).threads.keys().cloned().collect();
                data.sort();
                ok(proto::ThreadLoadedListResponse {
                    data,
                    next_cursor: None,
                })
            }
            methods::CONFIG_REQUIREMENTS_READ => {
                ok(proto::ConfigRequirementsReadResponse::default())
            }
            other => Err((METHOD_NOT_FOUND, format!("method not found: {other}"))),
        }
    }

    fn initialize(&self, connection: ConnectionId, params: proto::InitializeParams) -> ReplyResult {
        let mut state = lock(&self.state);
        let Some(conn) = state.connections.get_mut(&connection) else {
            return Err((INTERNAL_ERROR, "connection closed".into()));
        };
        if conn.initialized {
            return Err((INVALID_REQUEST, "Already initialized".into()));
        }
        conn.initialized = true;
        conn.client_name = params.client_info.name;
        if let Some(caps) = params.capabilities {
            conn.answers_questions = caps.request_user_input;
            conn.opt_out = caps
                .opt_out_notification_methods
                .unwrap_or_default()
                .into_iter()
                .collect();
        }
        ok(proto::InitializeResponse {
            user_agent: format!("hoocode/{}", self.config.version),
            codex_home: self.config.home.clone(),
            platform_family: if cfg!(windows) { "windows" } else { "unix" }.into(),
            platform_os: std::env::consts::OS.into(),
        })
    }

    fn load(
        self: &Arc<Self>,
        session: impl FnOnce(SessionHooks) -> Result<AgentSession, String>,
        created: i64,
    ) -> Result<Arc<LoadedThread>, String> {
        let gate = Arc::new(ServerGate {
            cwd: self.config.cwd.clone(),
            thread: Mutex::new(Weak::new()),
        });
        let ask = Arc::new(ServerAsk {
            thread: Mutex::new(Weak::new()),
        });
        let session = session(SessionHooks {
            gate: gate.clone(),
            ask: ask.clone(),
        })?;
        let id = session.session_id();
        if let Some(existing) = self.thread(&id) {
            session.dispose();
            self.factory.closed(&session);
            return Ok(existing);
        }
        let thread = Arc::new(LoadedThread {
            id: id.clone(),
            session: session.clone(),
            server: Arc::downgrade(self),
            state: Mutex::new(ThreadState {
                created,
                last_turn: items::last_turn_status(&session.messages()),
                ..Default::default()
            }),
            _subscription: Mutex::new(None),
            telling_subagents: Mutex::new(()),
        });
        *lock(&gate.thread) = Arc::downgrade(&thread);
        *lock(&ask.thread) = Arc::downgrade(&thread);
        let weak = Arc::downgrade(&thread);
        let subscription = session.subscribe(move |event| {
            if let Some(thread) = weak.upgrade() {
                thread.on_event(event);
            }
        });
        *lock(&thread._subscription) = Some(subscription);
        lock(&self.state).threads.insert(id, thread.clone());
        Ok(thread)
    }

    fn subscribe(&self, thread: &LoadedThread, connection: ConnectionId) {
        lock(&thread.state).subscribers.insert(connection);
    }

    fn session_response(
        &self,
        thread: &LoadedThread,
        include_turns: bool,
    ) -> proto::ThreadSessionResponse {
        let model = thread.session.model();
        let policy = lock(&thread.state).policy;
        let cwd = thread.session.cwd().to_string_lossy().into_owned();
        proto::ThreadSessionResponse {
            thread: thread.to_thread(include_turns),
            model: model.as_ref().map(|m| m.id.clone()).unwrap_or_default(),
            model_provider: model.map(|m| m.provider).unwrap_or_default(),
            service_tier: None,
            cwd,
            instruction_sources: vec![],
            approval_policy: policy.approval.as_str().into(),
            approvals_reviewer: "user".into(),
            sandbox: policy
                .sandbox
                .policy(&thread.session.cwd().to_string_lossy()),
            reasoning_effort: Some(thread.session.thinking_level().as_str().into()),
        }
    }

    fn check_cwd(&self, cwd: Option<&str>) -> Result<(), (i64, String)> {
        let Some(cwd) = cwd else { return Ok(()) };
        let wanted = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
        let ours =
            std::fs::canonicalize(&self.config.cwd).unwrap_or_else(|_| self.config.cwd.clone());
        if wanted == ours {
            Ok(())
        } else {
            Err((
                INVALID_PARAMS,
                format!(
                    "this server only serves {}; start one in {cwd} for that folder",
                    self.config.cwd.display()
                ),
            ))
        }
    }

    /// The scope entry a `model` param names. `None` without a name or a scope.
    fn scope_check(&self, name: Option<&str>) -> Result<Option<ScopedInfo>, (i64, String)> {
        let Some(name) = name else { return Ok(None) };
        self.factory.scoped(name).map_err(|e| (INVALID_PARAMS, e))
    }

    /// The model a thread's `model` param means, when it is not the thread's
    /// current one. `None` when no name was given or it is the current model.
    fn switch_for(
        &self,
        thread: &LoadedThread,
        name: Option<&str>,
    ) -> Result<Option<Model>, (i64, String)> {
        let Some(name) = name else { return Ok(None) };
        let same = thread
            .session
            .model()
            .is_some_and(|m| name == m.id || name == format!("{}/{}", m.provider, m.id));
        if same {
            return Ok(None);
        }
        self.factory.resolve_model(name).map(Some).ok_or_else(|| {
            (
                INVALID_PARAMS,
                format!("unknown or unavailable model {name}"),
            )
        })
    }

    async fn thread_start(
        self: &Arc<Self>,
        connection: ConnectionId,
        params: proto::ThreadStartParams,
    ) -> ReplyResult {
        self.check_cwd(params.cwd.as_deref())?;
        let scoped = self.scope_check(params.model.as_deref())?;
        let policy = ThreadPolicy::from_params(
            ThreadPolicy::default(),
            params.approval_policy.as_ref(),
            params.sandbox.as_deref(),
        )?;
        let model = scoped_name(params.model.as_deref(), scoped.as_ref());
        let factory = self.factory.clone();
        let thread = self
            .load(
                |hooks| factory.create(model.as_deref(), hooks),
                now_ms() / 1000,
            )
            .map_err(|e| (INTERNAL_ERROR, e))?;
        let applied = configure(
            &thread.session,
            None,
            scoped.as_ref(),
            params.effort.as_deref(),
        )
        .and_then(|()| self.set_client_tools(connection, &thread, params.dynamic_tools));
        if let Err(e) = applied {
            self.unload_if_unused(&thread.id);
            return Err(e);
        }
        thread
            .session
            .set_client_instructions(params.developer_instructions);
        lock(&thread.state).policy = policy;
        self.subscribe(&thread, connection);
        let response = self.session_response(&thread, false);
        thread.notify(
            methods::THREAD_STARTED,
            &proto::ThreadStartedNotification {
                thread: response.thread.clone(),
            },
        );
        ok(response)
    }

    /// Replace the thread's client tools with `specs`, named after `connection`'s client. `None`
    /// leaves them as they are.
    fn set_client_tools(
        &self,
        connection: ConnectionId,
        thread: &Arc<LoadedThread>,
        specs: Option<Vec<proto::DynamicToolSpec>>,
    ) -> Result<(), (i64, String)> {
        let Some(specs) = specs else { return Ok(()) };
        let client = lock(&self.state)
            .connections
            .get(&connection)
            .map(|c| c.client_name.clone())
            .unwrap_or_default();
        let tools = client_tool_definitions(specs, &client, thread);
        thread
            .session
            .set_client_tools(tools)
            .map_err(|e| (INVALID_PARAMS, format!("dynamicTools: {e}")))
    }

    fn find_saved(&self, id: &str) -> Option<SavedSession> {
        self.factory.list().into_iter().find(|s| s.id == id)
    }

    async fn thread_resume(
        self: &Arc<Self>,
        connection: ConnectionId,
        params: proto::ThreadResumeParams,
    ) -> ReplyResult {
        let scoped = self.scope_check(params.model.as_deref())?;
        // Checked against the defaults first, so a bad value loads nothing.
        ThreadPolicy::from_params(
            ThreadPolicy::default(),
            params.approval_policy.as_ref(),
            params.sandbox.as_deref(),
        )?;
        let target = scoped_name(params.model.as_deref(), scoped.as_ref());
        let mut fresh = false;
        let thread = match self.thread(&params.thread_id) {
            Some(thread) => thread,
            None => {
                let (path, created) = match (&params.path, self.find_saved(&params.thread_id)) {
                    (Some(path), saved) => {
                        (PathBuf::from(path), saved.map(|s| s.created).unwrap_or(0))
                    }
                    (None, Some(saved)) => (saved.path, saved.created),
                    (None, None) => {
                        return Err((INVALID_PARAMS, format!("no thread {}", params.thread_id)))
                    }
                };
                // Opened on the saved model, so the switch below compares the
                // named model with the saved one.
                let factory = self.factory.clone();
                let thread = self
                    .load(|hooks| factory.open(&path, None, hooks), created)
                    .map_err(|e| (INTERNAL_ERROR, e))?;
                fresh = true;
                thread
            }
        };
        // A loaded thread keeps its session. Its model, effort, client tools and policy change
        // only between turns, so a resume that names one during a turn is rejected.
        if busy(&thread) {
            if params.model.is_some()
                || params.effort.is_some()
                || params.dynamic_tools.is_some()
                || params.approval_policy.is_some()
                || params.sandbox.is_some()
                || params.developer_instructions.is_some()
            {
                return Err(turn_running());
            }
        } else {
            let applied = self
                .switch_for(&thread, target.as_deref())
                .and_then(|switch| {
                    let scoped = scoped.as_ref().filter(|_| switch.is_some());
                    configure(&thread.session, switch, scoped, params.effort.as_deref())
                })
                .and_then(|()| self.set_client_tools(connection, &thread, params.dynamic_tools));
            if let Err(e) = applied {
                if fresh {
                    self.unload_if_unused(&thread.id);
                }
                return Err(e);
            }
            if let Some(text) = params.developer_instructions {
                thread.session.set_client_instructions(Some(text));
            }
            let mut state = lock(&thread.state);
            if let Ok(policy) = ThreadPolicy::from_params(
                state.policy,
                params.approval_policy.as_ref(),
                params.sandbox.as_deref(),
            ) {
                state.policy = policy;
            }
        }
        self.subscribe(&thread, connection);
        ok(self.session_response(&thread, true))
    }

    /// Messages a connection gets right after a successful response: open
    /// server requests on a thread it just resumed, so it can answer them, then the plans of
    /// its recent turns.
    fn after_response(&self, method: &str, result: &Value) -> Vec<Value> {
        if method != methods::THREAD_RESUME {
            return vec![];
        }
        let Some(thread) = result["thread"]["id"]
            .as_str()
            .and_then(|id| self.thread(id))
        else {
            return vec![];
        };
        let mut messages = thread.pending_request_messages();
        messages.extend(thread.open_subagents_message());
        messages.extend(thread.plan_messages());
        messages
    }

    fn saved_to_thread(&self, saved: &SavedSession) -> Thread {
        if let Some(loaded) = self.thread(&saved.id) {
            return loaded.to_thread(false);
        }
        Thread {
            id: saved.id.clone(),
            session_id: saved.id.clone(),
            preview: saved.preview.clone(),
            ephemeral: false,
            model_provider: String::new(),
            cwd: saved.cwd.clone(),
            cli_version: self.config.version.clone(),
            source: "appServer".into(),
            status: ThreadStatus::NotLoaded,
            state: None,
            created_at: saved.created,
            updated_at: saved.modified,
            turns: vec![],
            path: Some(saved.path.to_string_lossy().into_owned()),
            name: saved.name.clone(),
            model: None,
            project_id: None,
        }
    }

    fn thread_list(&self, params: proto::ThreadListParams) -> ReplyResult {
        if params.archived == Some(true) {
            return ok(proto::ThreadListResponse {
                data: vec![],
                next_cursor: None,
                backwards_cursor: None,
            });
        }
        let saved = self.factory.list();
        let offset: usize = params
            .cursor
            .as_deref()
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let limit = params.limit.unwrap_or(50).clamp(1, 500) as usize;
        let page: Vec<Thread> = saved
            .iter()
            .skip(offset)
            .take(limit)
            .map(|s| self.saved_to_thread(s))
            .collect();
        let next = offset + page.len();
        ok(proto::ThreadListResponse {
            data: page,
            next_cursor: (next < saved.len()).then(|| next.to_string()),
            backwards_cursor: None,
        })
    }

    fn thread_read(&self, params: proto::ThreadReadParams) -> ReplyResult {
        if let Some(thread) = self.thread(&params.thread_id) {
            return ok(proto::ThreadReadResponse {
                thread: thread.to_thread(params.include_turns),
            });
        }
        let Some(saved) = self.find_saved(&params.thread_id) else {
            return Err((INVALID_PARAMS, format!("no thread {}", params.thread_id)));
        };
        let mut thread = self.saved_to_thread(&saved);
        let messages = read_messages(&saved.path);
        thread.state = Some(RunState::of_thread(
            &thread.status,
            items::last_turn_status(&messages),
        ));
        if params.include_turns {
            thread.turns = items::turns_from_messages(&messages, &saved.cwd);
        }
        ok(proto::ThreadReadResponse { thread })
    }

    fn thread_unsubscribe(
        &self,
        connection: ConnectionId,
        params: proto::ThreadUnsubscribeParams,
    ) -> ReplyResult {
        let Some(thread) = self.thread(&params.thread_id) else {
            return ok(proto::ThreadUnsubscribeResponse {
                status: proto::ThreadUnsubscribeStatus::NotLoaded,
            });
        };
        let removed = lock(&thread.state).subscribers.remove(&connection);
        if removed {
            self.unload_if_unused(&thread.id);
        }
        ok(proto::ThreadUnsubscribeResponse {
            status: if removed {
                proto::ThreadUnsubscribeStatus::Unsubscribed
            } else {
                proto::ThreadUnsubscribeStatus::NotSubscribed
            },
        })
    }

    fn loaded(&self, id: &str) -> Result<Arc<LoadedThread>, (i64, String)> {
        self.thread(id).ok_or_else(|| {
            (
                INVALID_PARAMS,
                format!("thread {id} is not loaded; call thread/resume first"),
            )
        })
    }

    async fn turn_start(self: &Arc<Self>, params: proto::TurnStartParams) -> ReplyResult {
        let thread = self.loaded(&params.thread_id)?;
        let text = items::input_text(&params.input);
        let images = input_images(&params.input)?;
        if text.trim().is_empty() && images.is_empty() {
            return Err((INVALID_PARAMS, "input is empty".into()));
        }
        // `model` and `effort` switch this turn and the ones after it.
        let scoped = self.scope_check(params.model.as_deref())?;
        let name = scoped_name(params.model.as_deref(), scoped.as_ref());
        let turn_id = new_id();
        let started_ms = now_ms();
        {
            // Reserve the turn before switching, so no other turn can start
            // while the model and effort change.
            let mut state = lock(&thread.state);
            if state.turn.is_some() || thread.session.is_streaming() {
                return Err(turn_running());
            }
            state.turn = Some(ActiveTurn {
                id: turn_id.clone(),
                started_ms,
                items: vec![],
                message_item: None,
                tools: HashMap::new(),
                declined: HashSet::new(),
                asked: HashSet::new(),
                interrupted: false,
                cancel_requested: false,
                error: None,
                plan: None,
                written: Vec::new(),
                subagents: Vec::new(),
            });
        }
        let applied = self
            .switch_for(&thread, name.as_deref())
            .and_then(|switch| {
                let scoped = scoped.as_ref().filter(|_| switch.is_some());
                configure(&thread.session, switch, scoped, params.effort.as_deref())
            });
        if let Err(e) = applied {
            lock(&thread.state).turn = None;
            return Err(e);
        }
        let turn = Turn {
            id: turn_id.clone(),
            items: vec![],
            status: TurnStatus::InProgress,
            error: None,
            started_at: Some(started_ms / 1000),
            completed_at: None,
            duration_ms: None,
        };
        thread.notify(
            methods::TURN_STARTED,
            &proto::TurnStartedNotification {
                thread_id: thread.id.clone(),
                turn: turn.clone(),
            },
        );
        thread.notify_status();
        let user_item = ThreadItem::UserMessage {
            id: new_id(),
            content: params.input.clone(),
        };
        thread.start_item(user_item.clone());
        thread.complete_item(user_item);

        let run = thread.clone();
        self.runtime.spawn(async move {
            let options = PromptOptions {
                images,
                source: hoocode_code_agent_session::InputSource::Rpc,
                ..Default::default()
            };
            let failure = run
                .session
                .prompt(&text, options)
                .await
                .err()
                .map(|e| e.to_string());
            run.finish_turn(failure);
        });
        ok(proto::TurnStartResponse { turn })
    }

    fn turn_steer(&self, params: proto::TurnSteerParams) -> ReplyResult {
        let thread = self.loaded(&params.thread_id)?;
        match thread.turn_id() {
            Some(id) if id == params.expected_turn_id => {}
            Some(id) => {
                return Err((
                    INVALID_REQUEST,
                    format!(
                        "expectedTurnId {} does not match the active turn {id}",
                        params.expected_turn_id
                    ),
                ))
            }
            None => return Err((INVALID_REQUEST, "no active turn to steer".into())),
        }
        let text = items::input_text(&params.input);
        let images = input_images(&params.input)?;
        thread
            .session
            .steer(&text, &images)
            .map_err(|e| (INVALID_REQUEST, e.to_string()))?;
        ok(proto::TurnSteerResponse {
            turn_id: params.expected_turn_id,
        })
    }

    async fn turn_interrupt(self: &Arc<Self>, params: proto::TurnInterruptParams) -> ReplyResult {
        let thread = self.loaded(&params.thread_id)?;
        if thread.turn_id().as_deref() != Some(params.turn_id.as_str()) {
            return Err((
                INVALID_REQUEST,
                format!("turn {} is not running", params.turn_id),
            ));
        }
        thread.with_turn(|t| t.interrupted = true);
        thread.close_all_requests();
        // Don't wait for the run to wind down: the client learns that from
        // `turn/completed`, and waiting here would block its other requests.
        let session = thread.session.clone();
        self.runtime.spawn(async move { session.abort().await });
        ok(proto::TurnInterruptResponse {})
    }

    fn model_list(&self, params: proto::ModelListParams) -> proto::ModelListResponse {
        let data = self
            .factory
            .models()
            .into_iter()
            .filter(|entry| params.include_hidden || !entry.hidden)
            .map(model_info)
            .collect();
        proto::ModelListResponse {
            data,
            next_cursor: None,
        }
    }
}

/// A `model/list` row: the levels the model supports, and the effort a new
/// thread starts with (medium when nothing says otherwise), clamped to it.
fn model_info(entry: ModelEntry) -> proto::ModelInfo {
    let model = &entry.model;
    let start = clamp_thinking_level(model, &entry.effort.unwrap_or(ThinkingLevel::Medium));
    let id = format!("{}/{}", model.provider, model.id);
    proto::ModelInfo {
        id: id.clone(),
        model: id,
        display_name: model.name.clone(),
        description: model.name.clone(),
        hidden: entry.hidden,
        is_default: entry.is_default,
        default_reasoning_effort: start.as_str().into(),
        supported_reasoning_efforts: get_supported_thinking_levels(model)
            .into_iter()
            .map(|level| proto::ReasoningEffortOption {
                reasoning_effort: level.as_str().into(),
                description: effort_description(&level).into(),
            })
            .collect(),
        input_modalities: vec!["text".into(), "image".into()],
        category: entry.category,
        alias: entry.alias,
    }
}

fn effort_description(level: &ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "No extra reasoning",
        ThinkingLevel::Minimal => "Minimal reasoning",
        ThinkingLevel::Low => "Light reasoning",
        ThinkingLevel::Medium => "Balanced reasoning (default)",
        ThinkingLevel::High => "Deep reasoning",
        ThinkingLevel::XHigh => "Extra deep reasoning",
        ThinkingLevel::Max => "Maximum reasoning",
    }
}

/// Every thinking level, lowest first.
fn all_efforts() -> Vec<ThinkingLevel> {
    vec![
        ThinkingLevel::Off,
        ThinkingLevel::Minimal,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::XHigh,
        ThinkingLevel::Max,
    ]
}

/// The thinking level a `reasoning_effort` name is. `none` is an alias of `off`.
fn parse_effort(name: &str) -> Option<ThinkingLevel> {
    let name = if name == "none" { "off" } else { name };
    all_efforts()
        .into_iter()
        .find(|level| level.as_str() == name)
}

/// The model to load for a `model` param: the scope entry's `provider/id`
/// (so an alias works), else the name as the client sent it.
fn scoped_name(name: Option<&str>, scoped: Option<&ScopedInfo>) -> Option<String> {
    scoped
        .map(|s| s.model.clone())
        .or_else(|| name.map(str::to_string))
}

/// A turn is running, or the session is streaming.
fn busy(thread: &LoadedThread) -> bool {
    thread.turn_id().is_some() || thread.session.is_streaming()
}

/// The error for a model or effort change (or a new turn) on a busy thread.
fn turn_running() -> (i64, String) {
    (
        INVALID_REQUEST,
        "a turn is already running; use turn/steer".into(),
    )
}

/// Applies a thread's model, then its effort. `model` is the model to switch
/// to (`None` keeps the current one). An explicit `effort` must be one the
/// model supports; it is checked before anything changes. Without one, a
/// `scoped` entry's effort applies, clamped to the model.
fn configure(
    session: &AgentSession,
    model: Option<Model>,
    scoped: Option<&ScopedInfo>,
    effort: Option<&str>,
) -> Result<(), (i64, String)> {
    let target = model.clone().or_else(|| session.model());
    let level = match effort {
        Some(name) => {
            let level = parse_effort(name).ok_or_else(|| {
                (
                    INVALID_PARAMS,
                    format!("unknown effort {name}; use one of {}", effort_names(None)),
                )
            })?;
            if let Some(target) = &target {
                if !get_supported_thinking_levels(target).contains(&level) {
                    return Err((
                        INVALID_PARAMS,
                        format!(
                            "effort {name} is not supported by {}; supported efforts: {}",
                            target.id,
                            effort_names(Some(target)),
                        ),
                    ));
                }
            }
            Some(level)
        }
        None => scoped
            .and_then(|s| s.effort.clone())
            .map(|level| match &target {
                Some(target) => clamp_thinking_level(target, &level),
                None => level,
            }),
    };
    if let Some(model) = model {
        session
            .set_model(model)
            .map_err(|e| (INVALID_PARAMS, e.to_string()))?;
    }
    if let Some(level) = level {
        session.set_thinking_level(level);
    }
    Ok(())
}

/// The effort names a model supports (all of them without a model), for errors.
fn effort_names(model: Option<&Model>) -> String {
    let levels = match model {
        Some(model) => get_supported_thinking_levels(model),
        None => all_efforts(),
    };
    levels
        .iter()
        .map(|level| level.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Image inputs → hoocode images. Data URLs and local files only.
fn input_images(input: &[UserInput]) -> Result<Vec<ImageContent>, (i64, String)> {
    let mut images = Vec::new();
    for item in input {
        match item {
            UserInput::Image { url } => {
                let Some(rest) = url.strip_prefix("data:") else {
                    return Err((INVALID_PARAMS, "only data: image URLs are supported".into()));
                };
                let Some((mime, data)) = rest.split_once(";base64,") else {
                    return Err((INVALID_PARAMS, "image URL must be base64".into()));
                };
                images.push(ImageContent {
                    data: data.into(),
                    media_type: mime.into(),
                });
            }
            UserInput::LocalImage { path } => {
                let bytes =
                    std::fs::read(path).map_err(|e| (INVALID_PARAMS, format!("{path}: {e}")))?;
                let mime = match Path::new(path).extension().and_then(|e| e.to_str()) {
                    Some("png") => "image/png",
                    Some("jpg" | "jpeg") => "image/jpeg",
                    Some("gif") => "image/gif",
                    Some("webp") => "image/webp",
                    _ => return Err((INVALID_PARAMS, format!("{path}: unsupported image type"))),
                };
                images.push(ImageContent {
                    data: base64_encode(&bytes),
                    media_type: mime.into(),
                });
            }
            _ => {}
        }
    }
    Ok(images)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Messages of a saved session file.
fn read_messages(path: &Path) -> Vec<AgentMessage> {
    let manager = hoocode_code_session::SessionManager::open_read_only(path, None, None);
    manager.build_context().messages
}

#[cfg(test)]
mod tests {
    use super::base64_encode;

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }
}
