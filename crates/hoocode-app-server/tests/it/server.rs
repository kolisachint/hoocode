#![allow(clippy::disallowed_methods)] // test code: #[tokio::test] expands to a runtime builder
//! The app-server end to end on the faux provider: a client talks JSON over
//! an in-memory line transport, exactly as over stdio.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use hoocode_agent_types::{AgentMessage, AgentToolResult, ToolOrigin};
use hoocode_ai_provider_faux::{
    faux_assistant_message, faux_tool_call, register_faux_provider, FauxModelDefinition,
    FauxProvider, FauxProviderRegistration, FauxResponseStep, RegisterFauxProviderOptions,
};
use hoocode_ai_types::{
    AssistantMessage, Content, Model, StopReason, ThinkingLevel, ToolCallContent,
    ToolResultMessage, UserContent, UserMessage,
};
use hoocode_app_server::{
    AppServer, ModelEntry, RunState, SavedSession, ScopedInfo, ServerConfig, SessionFactory,
    SessionHooks, Subagent,
};
use hoocode_code_agent_session::{
    create_agent_session, AgentSession, AgentSessionServices, BaseTools, CreateAgentSessionOptions,
    StaticResourceLoader,
};
use hoocode_code_models::{AuthLookup, ModelRegistry};
use hoocode_code_permissions::RelayRequest;
use hoocode_code_session::SessionManager;
use hoocode_code_settings::SettingsManager;
use hoocode_code_tool_api::ToolDefinition;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(10);

/// Every message any client received: `(request method for responses, message)`.
static RECORDED: Mutex<Vec<(Option<String>, Value)>> = Mutex::new(Vec::new());

/// Request id → method, for tagging responses.
static METHODS: Mutex<Vec<(i64, String)>> = Mutex::new(Vec::new());

fn record(value: &Value) {
    let method = value["id"].as_i64().and_then(|id| {
        METHODS
            .lock()
            .unwrap()
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, m)| m.clone())
    });
    let method = if value.get("method").is_some() {
        None
    } else {
        method
    };
    RECORDED.lock().unwrap().push((method, value.clone()));
}

/// Keep the global hoo-config (and anything else in the agent dir) out of
/// the real home. Shared by all tests in this binary.
fn isolate_agent_dir() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir =
            std::env::temp_dir().join(format!("hoocode-app-server-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // `auto_allow` comes from the global file only (a project cannot
        // add to it); the project picks the mode.
        std::fs::write(
            dir.join("hoo-config.json"),
            json!({"modes": {
                "ask": {"auto_allow": ["Read"]},
                "trusting": {"auto_allow": ["Read", "Shell"]},
                "images": {"auto_allow": ["Image"]},
                "videos": {"auto_allow": ["Video"]}
            }})
            .to_string(),
        )
        .unwrap();
        std::env::set_var("HOOCODE_CODING_AGENT_DIR", &dir);
    });
}

struct FauxAuth(String);

impl AuthLookup for FauxAuth {
    fn api_key(&self, provider: &str) -> Option<String> {
        (provider == self.0).then(|| "faux-key".to_string())
    }
}

/// A `bash` tool that doesn't run anything: it echoes its command.
fn fake_bash() -> ToolDefinition {
    ToolDefinition {
        origin: hoocode_code_tool_api::ToolOrigin::BuiltIn,
        render: None,
        ordered_start: false,
        abort_grace: None,
        preflight: None,
        background_when: None,
        background_placeholder: None,
        name: "Shell".into(),
        label: "Shell".into(),
        description: "bash tool".into(),
        prompt_snippet: None,
        prompt_guidelines: vec![],
        parameters: json!({"type": "object", "properties": {"command": {"type": "string"}}}),
        prepare_arguments: None,
        execution_mode: None,
        background: false,
        execute: Arc::new(|_id, params, _signal, _update, _ctx| {
            let command = params["command"].as_str().unwrap_or_default().to_string();
            Ok(AgentToolResult {
                content: vec![Content::text(format!("ran {command}"))],
                details: json!({}),
                terminate: false,
            })
        }),
    }
}

/// An `Image` tool of `origin` that does not make anything: it counts its runs.
fn fake_image(origin: hoocode_code_tool_api::ToolOrigin, runs: Arc<AtomicUsize>) -> ToolDefinition {
    ToolDefinition {
        origin,
        name: "Image".into(),
        label: "Image".into(),
        description: "image tool".into(),
        parameters: json!({"type": "object", "properties": {"prompt": {"type": "string"}}}),
        execute: Arc::new(move |_id, _params, _signal, _update, _ctx| {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok(AgentToolResult {
                content: vec![Content::text("drew a fox")],
                details: json!({}),
                terminate: false,
            })
        }),
        ..fake_bash()
    }
}

fn fake_write() -> ToolDefinition {
    ToolDefinition {
        name: "Write".into(),
        label: "Write".into(),
        description: "write tool".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}}),
        execute: Arc::new(|_id, params, _signal, _update, _ctx| {
            let path = params["path"].as_str().unwrap_or_default().to_string();
            Ok(AgentToolResult {
                content: vec![Content::text(format!("wrote {path}"))],
                details: json!({}),
                terminate: false,
            })
        }),
        ..fake_bash()
    }
}

/// The provider every faux model is registered under: `model/list` ids are `p/<id>`.
const PROVIDER: &str = "p";

/// A model that is never in the scope.
const OUT_OF_SCOPE: &str = "out-of-scope";

/// One model in the fake's model scope (`scopedModels`).
#[derive(Clone)]
struct ScopeEntry {
    id: &'static str,
    alias: Option<&'static str>,
    category: Option<&'static str>,
    effort: Option<ThinkingLevel>,
}

impl ScopeEntry {
    fn plain(id: &'static str) -> Self {
        Self {
            id,
            alias: None,
            category: None,
            effort: None,
        }
    }

    fn full_id(&self) -> String {
        format!("{PROVIDER}/{}", self.id)
    }
}

struct Factory {
    faux: Arc<FauxProvider>,
    dir: PathBuf,
    /// The model scope. `None`: every model is listed, none hidden.
    scope: Option<Vec<ScopeEntry>>,
    /// Tools a test adds to the fake ones.
    extra_tools: Vec<ToolDefinition>,
    /// What [`SessionFactory::subagents`] answers.
    subagents: Arc<Mutex<Vec<Subagent>>>,
}

impl Factory {
    /// The faux model a client's name means: `id` or `provider/id`.
    fn find(&self, name: &str) -> Option<Model> {
        self.faux
            .models()
            .iter()
            .find(|m| name == m.id || name == format!("{}/{}", m.provider, m.id))
            .cloned()
    }

    /// The model a session starts with: the named one, else the first.
    fn pick(&self, name: Option<&str>) -> Result<Model, String> {
        match name {
            Some(name) => self.find(name).ok_or_else(|| format!("no model {name}")),
            None => Ok(self.faux.get_model()),
        }
    }

    fn session(&self, model: Model, manager: SessionManager, hooks: SessionHooks) -> AgentSession {
        // `enableImage` on: the built-in Image tool is held back while it is off.
        let mut settings = serde_json::Map::new();
        settings.insert("enableImage".into(), json!(true));
        settings.insert("enableVideo".into(), json!(true));
        let services = AgentSessionServices {
            cwd: self.dir.clone(),
            agent_dir: self.dir.clone(),
            auth: Arc::new(FauxAuth(model.provider.clone())),
            settings: Arc::new(Mutex::new(SettingsManager::in_memory(settings))),
            model_registry: Arc::new(ModelRegistry::in_memory()),
            resource_loader: Arc::new(StaticResourceLoader::default()),
            diagnostics: vec![],
        };
        create_agent_session(
            &services,
            manager,
            CreateAgentSessionOptions {
                model: Some(model),
                base_tools: Some(BaseTools::Override(vec![])),
                custom_tools: vec![
                    fake_bash(),
                    fake_write(),
                    hoocode_code_tools_optin::create_ask_options_tool_definition(hooks.ask),
                    hoocode_code_tools_optin::create_todo_write_tool_definition(
                        hoocode_code_tools_optin::StoreRef::Global,
                    ),
                ]
                .into_iter()
                .chain(self.extra_tools.iter().cloned())
                .collect(),
                stream_fn: Some(Arc::new(self.faux.stream_fn())),
                permission_gate: Some(hooks.gate),
                ..Default::default()
            },
        )
        .session
    }

    fn sessions_dir(&self) -> PathBuf {
        self.dir.join("sessions")
    }
}

impl SessionFactory for Factory {
    fn create(&self, model: Option<&str>, hooks: SessionHooks) -> Result<AgentSession, String> {
        let model = self.pick(model)?;
        let manager = SessionManager::create(self.dir.to_string_lossy(), Some(self.sessions_dir()));
        Ok(self.session(model, manager, hooks))
    }

    fn open(
        &self,
        path: &Path,
        model: Option<&str>,
        hooks: SessionHooks,
    ) -> Result<AgentSession, String> {
        let manager = SessionManager::open(path, Some(self.sessions_dir()), None);
        // Like the real factory: no model named means the saved one.
        let saved = manager
            .build_context()
            .model
            .and_then(|m| self.find(&format!("{}/{}", m.provider, m.model_id)));
        let model = match (model, saved) {
            (None, Some(saved)) => saved,
            (model, _) => self.pick(model)?,
        };
        Ok(self.session(model, manager, hooks))
    }

    fn models(&self) -> Vec<ModelEntry> {
        let all = self.faux.models();
        let Some(scope) = &self.scope else {
            return all
                .iter()
                .enumerate()
                .map(|(i, m)| ModelEntry {
                    model: m.clone(),
                    is_default: i == 0,
                    hidden: false,
                    category: None,
                    alias: None,
                    effort: None,
                })
                .collect();
        };
        let scoped = scope.iter().enumerate().filter_map(|(i, e)| {
            let model = all.iter().find(|m| m.id == e.id)?.clone();
            Some(ModelEntry {
                model,
                is_default: i == 0,
                hidden: false,
                category: e.category.map(str::to_string),
                alias: e.alias.map(str::to_string),
                effort: e.effort.clone(),
            })
        });
        let others = all
            .iter()
            .filter(|m| !scope.iter().any(|e| e.id == m.id))
            .map(|m| ModelEntry {
                model: m.clone(),
                is_default: false,
                hidden: true,
                category: None,
                alias: None,
                effort: None,
            });
        scoped.chain(others).collect()
    }

    fn scoped(&self, name: &str) -> Result<Option<ScopedInfo>, String> {
        let Some(scope) = &self.scope else {
            return Ok(None);
        };
        let Some(entry) = scope
            .iter()
            .find(|e| e.alias == Some(name) || e.id == name || e.full_id() == name)
        else {
            let list = scope
                .iter()
                .map(|e| e.alias.map_or_else(|| e.full_id(), str::to_string))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "model {name} is not in your scoped models ({list})"
            ));
        };
        Ok(Some(ScopedInfo {
            model: entry.full_id(),
            effort: entry.effort.clone(),
            alias: entry.alias.map(str::to_string),
            category: entry.category.map(str::to_string),
        }))
    }

    fn resolve_model(&self, name: &str) -> Option<Model> {
        self.find(name)
    }

    fn subagents(&self, _file: &Path, _since_ms: i64) -> Vec<Subagent> {
        self.subagents.lock().unwrap().clone()
    }

    fn list(&self) -> Vec<SavedSession> {
        let mut out: Vec<SavedSession> =
            hoocode_code_session::manager::list_sessions(self.sessions_dir(), None)
                .unwrap_or_default()
                .into_iter()
                .map(|s| SavedSession {
                    id: s.id,
                    path: s.path,
                    cwd: s.cwd,
                    name: s.name,
                    preview: s.first_message,
                    created: s.created.timestamp(),
                    modified: s.modified.timestamp(),
                })
                .collect();
        out.sort_by_key(|s| std::cmp::Reverse(s.modified));
        out
    }
}

/// One client over an in-memory line transport.
struct Client {
    tx: tokio::io::DuplexStream,
    rx: mpsc::UnboundedReceiver<Value>,
    next_id: i64,
    /// Messages read while waiting for something else.
    backlog: Vec<Value>,
}

impl Client {
    fn connect(server: &AppServer) -> Self {
        let (client_side, server_side) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = tokio::io::split(server_side);
        tokio::spawn(hoocode_app_server::transport::serve_lines(
            server.handler(),
            server_read,
            server_write,
        ));
        let (client_read, client_write) = tokio::io::split(client_side);
        let (line_tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut lines = BufReader::new(client_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let value: Value = serde_json::from_str(&line).expect("server sent invalid JSON");
                assert!(
                    value.get("jsonrpc").is_none(),
                    "no jsonrpc field on the wire"
                );
                record(&value);
                if line_tx.send(value).is_err() {
                    break;
                }
            }
        });
        // Re-join the halves the test writes on.
        let (tx, mut pipe_out) = tokio::io::duplex(1 << 20);
        let mut client_write = client_write;
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut pipe_out, &mut client_write).await;
        });
        Client {
            tx,
            rx,
            next_id: 100,
            backlog: vec![],
        }
    }

    async fn send(&mut self, value: Value) {
        let mut line = serde_json::to_string(&value).unwrap();
        line.push('\n');
        self.tx.write_all(line.as_bytes()).await.unwrap();
    }

    /// The next message matching `pred` (earlier non-matching ones are kept).
    async fn next_where(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        if let Some(pos) = self.backlog.iter().position(&pred) {
            return self.backlog.remove(pos);
        }
        loop {
            let value = tokio::time::timeout(WAIT, self.rx.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("timed out waiting for {what}; backlog: {:#?}", self.backlog)
                })
                .expect("server closed");
            if pred(&value) {
                return value;
            }
            self.backlog.push(value);
        }
    }

    async fn notification(&mut self, method: &str) -> Value {
        let m = method.to_string();
        self.next_where(method, move |v| v["method"] == m && v.get("id").is_none())
            .await["params"]
            .clone()
    }

    async fn server_request(&mut self, method: &str) -> Value {
        let m = method.to_string();
        self.next_where(method, move |v| v["method"] == m && v.get("id").is_some())
            .await
    }

    /// Send a request; its full response (`result` or `error`).
    async fn call(&mut self, method: &str, params: Value) -> Value {
        static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1_000);
        self.next_id = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let id = self.next_id;
        METHODS.lock().unwrap().push((id, method.to_string()));
        self.send(json!({"id": id, "method": method, "params": params}))
            .await;
        self.next_where(method, move |v| v["id"] == id && v.get("method").is_none())
            .await
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let response = self.call(method, params).await;
        assert!(
            response.get("error").is_none(),
            "{method} failed: {response}"
        );
        response["result"].clone()
    }

    async fn initialize(&mut self) {
        self.initialize_with(json!({"experimentalApi": true})).await;
    }

    async fn initialize_with(&mut self, capabilities: Value) {
        self.ok(
            "initialize",
            json!({"clientInfo": {"name": "test", "version": "1"}, "capabilities": capabilities}),
        )
        .await;
        self.send(json!({"method": "initialized"})).await;
    }

    fn drain_backlog(&mut self) -> Vec<Value> {
        while let Ok(v) = self.rx.try_recv() {
            self.backlog.push(v);
        }
        std::mem::take(&mut self.backlog)
    }
}

struct Setup {
    server: AppServer,
    faux: Arc<FauxProvider>,
    _registration: FauxProviderRegistration,
    _temp: tempfile::TempDir,
    /// The workspace (the thread's cwd).
    dir: std::path::PathBuf,
    /// The subagents the running turn has.
    subagents: Arc<Mutex<Vec<Subagent>>>,
}

/// A server in a temp workspace. `ask_bash`: the workspace's mode asks
/// before bash (like hoobot's `discord` mode). The scope is `in-scope` only.
fn setup(ask_bash: bool) -> Setup {
    setup_with(ask_bash, Some(vec![ScopeEntry::plain("in-scope")]))
}

/// [`setup`] with a given model scope. The faux provider registers the
/// scoped models (reasoning on), then `out-of-scope`.
fn setup_with(ask_bash: bool, scope: Option<Vec<ScopeEntry>>) -> Setup {
    setup_tools(ask_bash, scope, Vec::new())
}

/// [`setup_with`] with extra tools added to the session.
fn setup_tools(
    ask_bash: bool,
    scope: Option<Vec<ScopeEntry>>,
    extra_tools: Vec<ToolDefinition>,
) -> Setup {
    isolate_agent_dir();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let mode = if ask_bash { "ask" } else { "trusting" };
    std::fs::create_dir_all(dir.join(".hoocode")).unwrap();
    std::fs::write(
        dir.join(".hoocode/hoo-config.json"),
        json!({"active_mode": mode}).to_string(),
    )
    .unwrap();
    let mut ids: Vec<&'static str> = match &scope {
        Some(entries) => entries.iter().map(|e| e.id).collect(),
        None => vec!["in-scope"],
    };
    ids.push(OUT_OF_SCOPE);
    let registration = register_faux_provider(RegisterFauxProviderOptions {
        provider: Some(PROVIDER.into()),
        models: ids
            .iter()
            .map(|id| FauxModelDefinition {
                reasoning: Some(true),
                ..FauxModelDefinition::new(*id)
            })
            .collect(),
        ..Default::default()
    });
    let faux = registration.provider().clone();
    let subagents = Arc::new(Mutex::new(Vec::new()));
    let server = AppServer::new(
        ServerConfig {
            version: "9.9.9".into(),
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.clone(),
        },
        Arc::new(Factory {
            faux: faux.clone(),
            dir: dir.clone(),
            scope,
            extra_tools,
            subagents: subagents.clone(),
        }),
    );
    Setup {
        subagents,
        server,
        faux,
        _registration: registration,
        _temp: temp,
        dir,
    }
}

fn reply(text: &str) -> FauxResponseStep {
    FauxResponseStep::Message(faux_assistant_message(text, Default::default()))
}

fn bash_call(command: &str) -> FauxResponseStep {
    FauxResponseStep::Message(faux_assistant_message(
        vec![faux_tool_call(
            "Shell",
            json!({"command": command}),
            Some("call-1".into()),
        )],
        hoocode_ai_provider_faux::FauxMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    ))
}

async fn start_thread(client: &mut Client) -> String {
    let result = client.ok("thread/start", json!({})).await;
    let id = result["thread"]["id"].as_str().unwrap().to_string();
    let started = client.notification("thread/started").await;
    assert_eq!(started["thread"]["id"], json!(id));
    id
}

async fn start_turn(client: &mut Client, thread: &str, text: &str) -> String {
    let result = client
        .ok("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": text, "text_elements": []}]}))
        .await;
    assert_eq!(result["turn"]["status"], json!("inProgress"));
    result["turn"]["id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_before_initialize_are_rejected() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    let r = c.call("thread/list", json!({})).await;
    assert_eq!(r["error"]["code"], json!(-32600));
    let init = c
        .ok(
            "initialize",
            json!({"clientInfo": {"name": "t", "version": "1"}}),
        )
        .await;
    assert_eq!(init["userAgent"], json!("hoocode/9.9.9"));
    assert!(init["codexHome"].is_string() && init["platformOs"].is_string());
    let r = c
        .call(
            "initialize",
            json!({"clientInfo": {"name": "t", "version": "1"}}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32600));
    let r = c.call("fuzzyFileSearch", json!({})).await;
    assert_eq!(r["error"]["code"], json!(-32601));
    let r = c.call("account/read", json!({})).await;
    assert_eq!(r["result"]["requiresOpenaiAuth"], json!(false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_list_leaves_out_hidden_models_unless_asked() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let ids = |r: &Value| -> Vec<String> {
        r["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    };
    let scoped = c.ok("model/list", json!({})).await;
    assert_eq!(ids(&scoped), vec!["p/in-scope"]);
    let all = c.ok("model/list", json!({"includeHidden": true})).await;
    assert_eq!(ids(&all), vec!["p/in-scope", "p/out-of-scope"]);
    assert_eq!(all["data"][1]["hidden"], json!(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_streams_items_and_completes() {
    let s = setup(false);
    s.faux.set_responses(vec![reply("hello there")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let turn = start_turn(&mut c, &thread, "hi").await;

    let started = c.notification("turn/started").await;
    assert_eq!(started["turn"]["id"], json!(turn));
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let items = completed["turn"]["items"].as_array().unwrap();
    assert_eq!(items[0]["type"], json!("userMessage"));
    assert_eq!(items.last().unwrap()["type"], json!("agentMessage"));
    assert_eq!(items.last().unwrap()["text"], json!("hello there"));

    let rest = c.drain_backlog();
    let deltas: String = rest
        .iter()
        .filter(|v| v["method"] == "item/agentMessage/delta")
        .map(|v| v["params"]["delta"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(deltas, "hello there");
    assert!(rest.iter().any(|v| v["method"] == "item/started"
        && v["params"]["item"]["type"] == "agentMessage"
        && v["params"]["startedAtMs"].is_i64()));

    // A second turn on the same thread works.
    s.faux.set_responses(vec![reply("again")]);
    start_turn(&mut c, &thread, "more").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bash_asks_and_accept_runs_it() {
    let s = setup(true);
    s.faux
        .set_responses(vec![bash_call("make"), reply("listed")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let turn = start_turn(&mut c, &thread, "list").await;

    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(request["params"]["command"], json!("make"));
    assert_eq!(request["params"]["threadId"], json!(thread));
    assert_eq!(request["params"]["turnId"], json!(turn));
    assert_eq!(request["params"]["itemId"], json!("call-1"));
    c.send(json!({"id": request["id"], "result": {"decision": "accept"}}))
        .await;

    let resolved = c.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], request["id"]);
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let cmd = completed["turn"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "commandExecution")
        .unwrap()
        .clone();
    assert_eq!(cmd["status"], json!("completed"));
    assert_eq!(cmd["aggregatedOutput"], json!("ran make"));
    assert_eq!(cmd["state"], json!("done"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decline_blocks_the_tool_and_the_turn_continues() {
    let s = setup(true);
    s.faux
        .set_responses(vec![bash_call("rm -rf /"), reply("ok, I won't")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    start_turn(&mut c, &thread, "clean up").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.send(json!({"id": request["id"], "result": {"decision": "decline"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let items = completed["turn"]["items"].as_array().unwrap();
    let cmd = items
        .iter()
        .find(|i| i["type"] == "commandExecution")
        .unwrap();
    assert_eq!(cmd["status"], json!("declined"));
    assert_eq!(cmd["state"], json!("stopped"));
    assert_eq!(items.last().unwrap()["text"], json!("ok, I won't"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_denies_and_interrupts() {
    let s = setup(true);
    s.faux
        .set_responses(vec![bash_call("make"), reply("should not run")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    start_turn(&mut c, &thread, "x").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.send(json!({"id": request["id"], "result": {"decision": "cancel"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("interrupted"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_for_session_skips_later_prompts() {
    let s = setup(true);
    s.faux.set_responses(vec![
        bash_call("make"),
        bash_call("make test"),
        reply("done"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    start_turn(&mut c, &thread, "x").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.send(json!({"id": request["id"], "result": {"decision": "acceptForSession"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let rest = c.drain_backlog();
    assert!(
        !rest
            .iter()
            .any(|v| v["method"] == "item/commandExecution/requestApproval"),
        "second bash call must not ask"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_denies_open_approval() {
    let s = setup(true);
    s.faux
        .set_responses(vec![bash_call("sleep 100"), reply("never")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let turn = start_turn(&mut c, &thread, "x").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.ok(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    )
    .await;
    let resolved = c.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], request["id"]);
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("interrupted"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_clients_share_a_thread_and_first_answer_wins() {
    let s = setup(true);
    s.faux.set_responses(vec![bash_call("make"), reply("done")]);
    let mut a = Client::connect(&s.server);
    let mut b = Client::connect(&s.server);
    a.initialize().await;
    b.initialize().await;
    let thread = start_thread(&mut a).await;
    let resumed = b.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(resumed["thread"]["id"], json!(thread));
    assert_eq!(resumed["sandbox"], json!({"type": "dangerFullAccess"}));

    start_turn(&mut a, &thread, "x").await;
    let ra = a
        .server_request("item/commandExecution/requestApproval")
        .await;
    let rb = b
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(ra["id"], rb["id"], "one id for every subscriber");

    b.send(json!({"id": rb["id"], "result": {"decision": "accept"}}))
        .await;
    // The two connections are independent, so A's answer is only "late"
    // once B's has been taken: wait for that, then A's is ignored.
    let resolved = a.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], ra["id"]);
    a.send(json!({"id": ra["id"], "result": {"decision": "decline"}}))
        .await;
    let resolved = b.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], ra["id"]);
    for c in [&mut a, &mut b] {
        let completed = c.notification("turn/completed").await;
        let cmd = completed["turn"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["type"] == "commandExecution")
            .unwrap()
            .clone();
        assert_eq!(cmd["status"], json!("completed"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reconnecting_client_gets_the_open_approval() {
    let s = setup(true);
    s.faux.set_responses(vec![bash_call("make"), reply("done")]);
    let mut a = Client::connect(&s.server);
    a.initialize().await;
    let thread = start_thread(&mut a).await;
    // Keep the thread loaded while A goes away.
    let mut keeper = Client::connect(&s.server);
    keeper.initialize().await;
    keeper
        .ok("thread/resume", json!({"threadId": thread}))
        .await;
    start_turn(&mut a, &thread, "x").await;
    let first = a
        .server_request("item/commandExecution/requestApproval")
        .await;
    drop(a);

    let mut b = Client::connect(&s.server);
    b.initialize().await;
    let resumed = b.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(resumed["thread"]["status"]["type"], json!("active"));
    let replayed = b
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(replayed["id"], first["id"]);
    b.send(json!({"id": replayed["id"], "result": {"decision": "accept"}}))
        .await;
    let completed = b.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steer_needs_the_active_turn_id() {
    let s = setup(false);
    s.faux.set_responses(vec![
        FauxResponseStep::async_factory(|_, _, _, _| async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Ok(faux_assistant_message("first", Default::default()))
        }),
        reply("after steer"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let turn = start_turn(&mut c, &thread, "x").await;
    let bad = c
        .call("turn/steer", json!({"threadId": thread, "expectedTurnId": "nope", "input": [{"type": "text", "text": "y"}]}))
        .await;
    assert!(bad.get("error").is_some());
    let again = c
        .call(
            "turn/start",
            json!({"threadId": thread, "input": [{"type": "text", "text": "z"}]}),
        )
        .await;
    assert!(again.get("error").is_some(), "one turn at a time");
    let good = c
        .ok("turn/steer", json!({"threadId": thread, "expectedTurnId": turn, "input": [{"type": "text", "text": "also this"}]}))
        .await;
    assert_eq!(good["turnId"], json!(turn));
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let texts: Vec<&str> = completed["turn"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["type"] == "agentMessage")
        .map(|i| i["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, vec!["first", "after steer"]);
}

/// A saved session with a background subagent's notice mid-run: `thread/read`
/// rebuilds one turn, not two, and the notice is no item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thread_read_keeps_one_turn_when_a_notice_arrived() {
    let s = setup(false);
    let sessions = s.dir.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let mut manager = SessionManager::create(s.dir.to_string_lossy(), Some(sessions));
    let id = "thread-with-notice".to_string();
    manager
        .new_session(hoocode_code_session::NewSessionOptions {
            id: Some(id.clone()),
            ..Default::default()
        })
        .expect("a session file");
    let user = |text: &str| {
        AgentMessage::User(UserMessage {
            content: UserContent::Text(text.into()),
            timestamp: 1_000,
        })
    };
    manager.append_message(user("audit the db layer"));
    manager.append_message(AgentMessage::Assistant(AssistantMessage {
        content: vec![Content::ToolCall(ToolCallContent {
            id: "todo-1".into(),
            name: "TodoWrite".into(),
            arguments: json!({"todos": [{"content": "Audit the db layer", "status": "in_progress"}]}),
            thought_signature: None,
        })],
        stop_reason: StopReason::ToolUse,
        ..Default::default()
    }));
    manager.append_message(AgentMessage::ToolResult(ToolResultMessage {
        duration_ms: None,
        tool_call_id: "todo-1".into(),
        tool_name: "TodoWrite".into(),
        content: vec![],
        details: None,
        is_error: false,
        timestamp: 2_000,
    }));
    manager.append_message(user(
        "› ● explore#1  audit the db layer · done · haiku-5-5\n  toolu_01Hx7 · resume_task_id: explore#1 · full result below\nexplore#1 (\"audit the db layer\") finished ● — Mapped it.",
    ));
    manager.append_message(AgentMessage::Assistant(AssistantMessage {
        content: vec![Content::text("done")],
        stop_reason: StopReason::Stop,
        timestamp: 3_000,
        ..Default::default()
    }));
    hoocode_code_session::flush_session_writes(Duration::from_secs(1)).unwrap();
    drop(manager);

    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let read = c
        .ok("thread/read", json!({"threadId": id, "includeTurns": true}))
        .await;
    let turns = read["thread"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1, "{read}");
    let items = turns[0]["items"].as_array().unwrap();
    assert_eq!(
        items.iter().filter(|i| i["type"] == "userMessage").count(),
        1,
        "the notice is no user item: {items:#?}"
    );
    assert!(items
        .iter()
        .any(|i| i["type"] == "agentMessage" && i["text"] == "done"));
    assert!(!items.iter().any(|i| i["type"] == "userMessage"
        && i["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with('›'))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_read_and_resume_from_disk() {
    let s = setup(false);
    s.faux.set_responses(vec![reply("saved answer")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    start_turn(&mut c, &thread, "remember me").await;
    c.notification("turn/completed").await;
    let unsub = c
        .ok("thread/unsubscribe", json!({"threadId": thread}))
        .await;
    assert_eq!(unsub["status"], json!("unsubscribed"));

    let list = c.ok("thread/list", json!({"limit": 10})).await;
    let entry = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == json!(thread))
        .unwrap()
        .clone();
    assert_eq!(entry["status"]["type"], json!("notLoaded"));
    assert!(entry["state"].is_null(), "list does not load the thread");
    assert_eq!(entry["preview"], json!("remember me"));
    assert!(list["nextCursor"].is_null());
    assert!(entry.get("projectId").is_some());

    let read = c
        .ok(
            "thread/read",
            json!({"threadId": thread, "includeTurns": true}),
        )
        .await;
    assert_eq!(read["thread"]["state"], json!("done"));
    let turns = read["thread"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["items"][1]["text"], json!("saved answer"));

    let resumed = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(resumed["thread"]["status"]["type"], json!("idle"));
    assert_eq!(resumed["thread"]["state"], json!("done"));
    assert_eq!(resumed["thread"]["turns"].as_array().unwrap().len(), 1);
    s.faux.set_responses(vec![reply("still here")]);
    start_turn(&mut c, &thread, "again").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
}

// ---------------------------------------------------------------------------
// Schema conformance against Codex's own JSON schemas, generated at test time
// (`scripts/codex-schema.sh`, into target/; never checked in).

fn schema_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/codex-schema")
}

/// Definition name in the v2 bundle, or a standalone file, per message.
fn schema_for(kind: &str, method: &str) -> Option<&'static str> {
    Some(match (kind, method) {
        ("notification", "thread/started") => "ThreadStartedNotification",
        ("notification", "thread/status/changed") => "ThreadStatusChangedNotification",
        ("notification", "turn/started") => "TurnStartedNotification",
        ("notification", "turn/completed") => "TurnCompletedNotification",
        ("notification", "item/started") => "ItemStartedNotification",
        ("notification", "item/completed") => "ItemCompletedNotification",
        ("notification", "item/agentMessage/delta") => "AgentMessageDeltaNotification",
        ("notification", "serverRequest/resolved") => "ServerRequestResolvedNotification",
        ("notification", "error") => "ErrorNotification",
        ("response", "thread/start") => "ThreadStartResponse",
        ("response", "thread/resume") => "ThreadResumeResponse",
        ("response", "thread/list") => "ThreadListResponse",
        ("response", "thread/read") => "ThreadReadResponse",
        ("response", "thread/unsubscribe") => "ThreadUnsubscribeResponse",
        ("response", "thread/loaded/list") => "ThreadLoadedListResponse",
        ("response", "turn/start") => "TurnStartResponse",
        ("response", "turn/steer") => "TurnSteerResponse",
        ("response", "turn/interrupt") => "TurnInterruptResponse",
        ("response", "account/read") => "GetAccountResponse",
        ("response", "model/list") => "ModelListResponse",
        ("response", "configRequirements/read") => "ConfigRequirementsReadResponse",
        ("response", "skills/list") => "SkillsListResponse",
        ("response", "initialize") => "file:v1/InitializeResponse.json",
        ("request", "item/commandExecution/requestApproval") => {
            "file:CommandExecutionRequestApprovalParams.json"
        }
        ("request", "item/fileChange/requestApproval") => {
            "file:FileChangeRequestApprovalParams.json"
        }
        _ => return None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a codex binary; run scripts/codex-schema.sh, then --ignored"]
async fn schema_conformance() {
    let dir = schema_dir();
    let bundle_path = dir.join("codex_app_server_protocol.v2.schemas.json");
    if !bundle_path.exists() {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/codex-schema.sh");
        let _ = std::process::Command::new(script).status();
    }
    let Ok(bundle) = std::fs::read_to_string(&bundle_path) else {
        eprintln!("skipping: no Codex schemas at {}", dir.display());
        return;
    };
    let bundle: Value = serde_json::from_str(&bundle).unwrap();

    // A scenario that touches every message type we send.
    let s = setup(true);
    s.faux.set_responses(vec![
        reply("hello"),
        bash_call("ls"),
        reply("ran it"),
        bash_call("rm x"),
        reply("ok"),
        bash_call("sleep 9"),
        FauxResponseStep::Message(faux_assistant_message(
            "",
            hoocode_ai_provider_faux::FauxMessageOptions {
                stop_reason: Some(StopReason::Error),
                error_message: Some("boom".into()),
                ..Default::default()
            },
        )),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    for (method, params) in [
        ("account/read", json!({"refreshToken": false})),
        ("model/list", json!({"includeHidden": true})),
        ("configRequirements/read", json!({})),
        ("skills/list", json!({"cwds": ["/x"]})),
        ("thread/loaded/list", json!({})),
    ] {
        c.ok(method, params).await;
    }
    let thread = start_thread(&mut c).await;
    start_turn(&mut c, &thread, "hi").await;
    c.notification("turn/completed").await;
    start_turn(&mut c, &thread, "run ls").await;
    let r = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.send(json!({"id": r["id"], "result": {"decision": "accept"}}))
        .await;
    c.notification("turn/completed").await;
    start_turn(&mut c, &thread, "remove").await;
    let r = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.send(json!({"id": r["id"], "result": {"decision": "decline"}}))
        .await;
    c.notification("turn/completed").await;
    let turn = start_turn(&mut c, &thread, "wait").await;
    c.server_request("item/commandExecution/requestApproval")
        .await;
    c.ok(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    )
    .await;
    c.notification("turn/completed").await;
    start_turn(&mut c, &thread, "fail").await;
    c.notification("turn/completed").await;
    c.ok("thread/list", json!({"limit": 5})).await;
    c.ok(
        "thread/read",
        json!({"threadId": thread, "includeTurns": true}),
    )
    .await;
    c.ok("thread/resume", json!({"threadId": thread})).await;
    c.ok("thread/unsubscribe", json!({"threadId": thread}))
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let recorded = RECORDED.lock().unwrap().clone();
    let mut seen = std::collections::BTreeSet::new();
    let mut failures = Vec::new();
    for (response_to, message) in &recorded {
        let (kind, method, payload) = if let Some(m) = message["method"].as_str() {
            if message.get("id").is_some() {
                ("request", m.to_string(), &message["params"])
            } else {
                ("notification", m.to_string(), &message["params"])
            }
        } else if message.get("result").is_some() {
            let Some(m) = response_to else { continue };
            ("response", m.clone(), &message["result"])
        } else {
            continue; // error responses: shape checked by the protocol crate
        };
        let Some(name) = schema_for(kind, &method) else {
            failures.push(format!("{kind} {method}: no schema mapping"));
            continue;
        };
        seen.insert(format!("{kind} {method}"));
        let schema = match name.strip_prefix("file:") {
            Some(file) => {
                serde_json::from_str(&std::fs::read_to_string(dir.join(file)).unwrap()).unwrap()
            }
            None => json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$ref": format!("#/definitions/{name}"),
                "definitions": bundle["definitions"],
            }),
        };
        let validator = jsonschema::draft7::new(&schema)
            .unwrap_or_else(|e| panic!("bad schema for {name}: {e}"));
        for error in validator.iter_errors(payload) {
            failures.push(format!(
                "{kind} {method} ({name}) at {}: {error}",
                error.instance_path()
            ));
        }
    }
    eprintln!("checked {} messages; types: {seen:#?}", recorded.len());
    for expected in [
        "notification error",
        "notification item/agentMessage/delta",
        "notification serverRequest/resolved",
        "request item/commandExecution/requestApproval",
        "response initialize",
        "response thread/resume",
    ] {
        assert!(
            seen.contains(expected),
            "scenario never produced {expected}"
        );
    }
    assert!(
        failures.is_empty(),
        "{} schema failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn a_turn_whose_retry_got_through_is_completed() {
    let s = setup(true);
    s.faux.set_responses(vec![
        FauxResponseStep::Message(faux_assistant_message(
            "",
            hoocode_ai_provider_faux::FauxMessageOptions {
                stop_reason: Some(StopReason::Error),
                error_message: Some("429 rate limit exceeded".into()),
                ..Default::default()
            },
        )),
        reply("done"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    start_turn(&mut c, &thread, "go").await;
    let done = c.notification("turn/completed").await;
    let done = done.get("params").unwrap_or(&done);
    assert_eq!(done["turn"]["status"], "completed", "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_start_rejects_an_unknown_model() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let r = c
        .call(
            "turn/start",
            json!({"threadId": thread, "model": "no-such-model", "input": [{"type": "text", "text": "x"}]}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32602));
    // The current model by name is fine.
    s.faux.set_responses(vec![reply("ok")]);
    let current = s.faux.get_model().id;
    c.ok(
        "turn/start",
        json!({"threadId": thread, "model": current, "input": [{"type": "text", "text": "x"}]}),
    )
    .await;
    assert_eq!(
        c.notification("turn/completed").await["turn"]["status"],
        json!("completed")
    );
}

/// The `supportedReasoningEfforts` names of one `model/list` row.
fn efforts_of(row: &Value) -> Vec<String> {
    row["supportedReasoningEfforts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["reasoningEffort"].as_str().unwrap().to_string())
        .collect()
}

/// `model/list` follows the scope: scoped models first, in scope order (not
/// registration order), each with its category, alias and effort; the rest
/// are hidden.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_list_carries_scope_category_alias_and_efforts() {
    let s = setup_with(
        false,
        Some(vec![
            ScopeEntry {
                id: "second",
                alias: None,
                category: Some("fast"),
                effort: None,
            },
            ScopeEntry {
                id: "in-scope",
                alias: Some("big"),
                category: Some("capable"),
                effort: Some(ThinkingLevel::High),
            },
        ]),
    );
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let ids = |r: &Value| -> Vec<String> {
        r["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    };
    let scoped = c.ok("model/list", json!({})).await;
    assert_eq!(ids(&scoped), vec!["p/second", "p/in-scope"]);
    let all = c.ok("model/list", json!({"includeHidden": true})).await;
    assert_eq!(ids(&all), vec!["p/second", "p/in-scope", "p/out-of-scope"]);

    let fast = &all["data"][0];
    assert_eq!(fast["isDefault"], json!(true));
    assert_eq!(fast["hidden"], json!(false));
    assert_eq!(fast["category"], json!("fast"));
    assert!(fast.get("alias").is_none(), "no alias: {fast}");
    // No effort in the scope: a new thread starts at medium.
    assert_eq!(fast["defaultReasoningEffort"], json!("medium"));

    let big = &all["data"][1];
    assert_eq!(big["isDefault"], json!(false));
    assert_eq!(big["category"], json!("capable"));
    assert_eq!(big["alias"], json!("big"));
    assert_eq!(big["defaultReasoningEffort"], json!("high"));
    // A reasoning model: every level up to high; xhigh needs a mapping.
    assert_eq!(
        efforts_of(big),
        vec!["off", "minimal", "low", "medium", "high"]
    );

    let hidden = &all["data"][2];
    assert_eq!(hidden["hidden"], json!(true));
    assert_eq!(hidden["isDefault"], json!(false));
    assert!(hidden.get("category").is_none(), "{hidden}");
}

/// A model outside the scope is -32602 on `thread/start`, `thread/resume` and
/// `turn/start`, and the thread keeps its model.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_outside_the_scope_is_rejected() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let scope_error = "model p/out-of-scope is not in your scoped models (p/in-scope)";

    let r = c
        .call("thread/start", json!({"model": "p/out-of-scope"}))
        .await;
    assert_eq!(r["error"]["code"], json!(-32602));
    assert_eq!(r["error"]["message"], json!(scope_error));

    let started = c.ok("thread/start", json!({})).await;
    let thread = started["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;
    let before = c.ok("thread/resume", json!({"threadId": thread})).await["model"].clone();

    let r = c
        .call(
            "thread/resume",
            json!({"threadId": thread, "model": "out-of-scope"}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32602));
    assert_eq!(
        r["error"]["message"],
        json!("model out-of-scope is not in your scoped models (p/in-scope)")
    );

    let r = c
        .call(
            "turn/start",
            json!({"threadId": thread, "model": "p/out-of-scope", "input": [{"type": "text", "text": "x"}]}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32602));
    assert_eq!(r["error"]["message"], json!(scope_error));

    let after = c.ok("thread/resume", json!({"threadId": thread})).await["model"].clone();
    assert_eq!(after, before, "a rejected model must not switch the thread");
}

/// An explicit `effort` is applied on `thread/start` and `thread/resume`, and
/// reported as `reasoningEffort`. A resume without one keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicit_effort_is_applied_and_reported() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;

    let started = c.ok("thread/start", json!({"effort": "high"})).await;
    assert_eq!(started["reasoningEffort"], json!("high"));
    let thread = started["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;

    let resumed = c
        .ok(
            "thread/resume",
            json!({"threadId": thread, "effort": "low"}),
        )
        .await;
    assert_eq!(resumed["reasoningEffort"], json!("low"));
    let again = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(again["reasoningEffort"], json!("low"));
}

/// Switching to a scoped model with no effort of its own applies the scope
/// entry's effort, clamped to the model.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scoped_effort_applies_when_the_model_switches() {
    let s = setup_with(
        false,
        Some(vec![
            ScopeEntry::plain("in-scope"),
            ScopeEntry {
                id: "second",
                alias: Some("quick"),
                category: Some("fast"),
                effort: Some(ThinkingLevel::Low),
            },
        ]),
    );
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;

    s.faux.set_responses(vec![reply("ok")]);
    c.ok(
        "turn/start",
        json!({"threadId": thread, "model": "quick", "input": [{"type": "text", "text": "x"}]}),
    )
    .await;
    assert_eq!(
        c.notification("turn/completed").await["turn"]["status"],
        json!("completed")
    );
    let resumed = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(resumed["reasoningEffort"], json!("low"));
    assert_eq!(resumed["model"], json!("second"));
}

/// An effort the model does not support, and an unknown effort name, are
/// -32602 on every method that takes one; the thread keeps its effort.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unsupported_or_unknown_effort_is_rejected() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let unsupported = "effort xhigh is not supported by in-scope; supported efforts: off, minimal, low, medium, high";

    let r = c.call("thread/start", json!({"effort": "xhigh"})).await;
    assert_eq!(r["error"]["code"], json!(-32602));
    assert_eq!(r["error"]["message"], json!(unsupported));
    let r = c.call("thread/start", json!({"effort": "turbo"})).await;
    assert_eq!(r["error"]["code"], json!(-32602));
    assert_eq!(
        r["error"]["message"],
        json!("unknown effort turbo; use one of off, minimal, low, medium, high, xhigh, max")
    );

    let started = c.ok("thread/start", json!({"effort": "low"})).await;
    let thread = started["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;

    let r = c
        .call(
            "thread/resume",
            json!({"threadId": thread, "effort": "xhigh"}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32602));
    assert_eq!(r["error"]["message"], json!(unsupported));
    let r = c
        .call(
            "turn/start",
            json!({"threadId": thread, "effort": "xhigh", "input": [{"type": "text", "text": "x"}]}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32602));
    assert_eq!(r["error"]["message"], json!(unsupported));

    let resumed = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(resumed["reasoningEffort"], json!("low"));
}

/// With no model scope, any model is accepted and an effort is applied to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_scope_any_model_is_accepted_and_an_effort_applied() {
    let s = setup_with(false, None);
    s.faux.set_responses(vec![reply("ok")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let started = c
        .ok(
            "thread/start",
            json!({"model": OUT_OF_SCOPE, "effort": "low"}),
        )
        .await;
    let thread = started["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;
    assert_eq!(started["model"], json!(OUT_OF_SCOPE));
    assert_eq!(started["reasoningEffort"], json!("low"));

    c.ok(
        "turn/start",
        json!({"threadId": thread, "model": "in-scope", "effort": "high", "input": [{"type": "text", "text": "x"}]}),
    )
    .await;
    assert_eq!(
        c.notification("turn/completed").await["turn"]["status"],
        json!("completed")
    );
    let resumed = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(resumed["model"], json!("in-scope"));
    assert_eq!(resumed["reasoningEffort"], json!("high"));
}

/// `thread/resume` on a thread whose turn is running is rejected when it names
/// a model or an effort, with the error `turn/start` gives. Without them it
/// still resumes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resuming_a_busy_thread_with_an_effort_is_rejected() {
    let s = setup(true);
    s.faux.set_responses(vec![bash_call("make"), reply("done")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let turn = start_turn(&mut c, &thread, "x").await;
    c.server_request("item/commandExecution/requestApproval")
        .await;

    let r = c
        .call(
            "thread/resume",
            json!({"threadId": thread, "effort": "low"}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32600));
    assert_eq!(
        r["error"]["message"],
        json!("a turn is already running; use turn/steer")
    );
    let r = c
        .call(
            "thread/resume",
            json!({"threadId": thread, "model": "in-scope"}),
        )
        .await;
    assert_eq!(r["error"]["code"], json!(-32600));
    c.ok("thread/resume", json!({"threadId": thread})).await;

    c.ok(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    )
    .await;
    assert_eq!(
        c.notification("turn/completed").await["turn"]["status"],
        json!("interrupted")
    );
}

/// `none` is accepted as an alias of `off`, on start and on resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn effort_none_is_an_alias_of_off() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let started = c.ok("thread/start", json!({"effort": "none"})).await;
    let thread = started["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;
    assert_eq!(started["reasoningEffort"], json!("off"));

    c.ok(
        "thread/resume",
        json!({"threadId": thread, "effort": "high"}),
    )
    .await;
    let resumed = c
        .ok(
            "thread/resume",
            json!({"threadId": thread, "effort": "none"}),
        )
        .await;
    assert_eq!(resumed["reasoningEffort"], json!("off"));
}

/// Switching to a scoped model with no effort of its own keeps the thread's
/// current effort.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scoped_model_without_an_effort_keeps_the_current_one() {
    let s = setup_with(
        false,
        Some(vec![
            ScopeEntry::plain("in-scope"),
            ScopeEntry::plain("second"),
        ]),
    );
    s.faux.set_responses(vec![reply("ok")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let started = c.ok("thread/start", json!({"effort": "high"})).await;
    let thread = started["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;

    c.ok(
        "turn/start",
        json!({"threadId": thread, "model": "second", "input": [{"type": "text", "text": "x"}]}),
    )
    .await;
    assert_eq!(
        c.notification("turn/completed").await["turn"]["status"],
        json!("completed")
    );
    let resumed = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(resumed["model"], json!("second"));
    assert_eq!(resumed["reasoningEffort"], json!("high"));
}

/// A saved thread that is not loaded: naming a model that differs from the
/// saved one switches to it and applies its scoped effort. Resuming without a
/// model keeps the saved effort.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resuming_an_unloaded_thread_applies_the_scoped_effort_on_a_switch() {
    let s = setup_with(
        false,
        Some(vec![
            ScopeEntry::plain("in-scope"),
            ScopeEntry {
                id: "second",
                alias: Some("quick"),
                category: None,
                effort: Some(ThinkingLevel::Minimal),
            },
        ]),
    );
    s.faux.set_responses(vec![reply("ok")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let started = c.ok("thread/start", json!({"effort": "high"})).await;
    let thread = started["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;
    c.ok(
        "turn/start",
        json!({"threadId": thread, "input": [{"type": "text", "text": "x"}]}),
    )
    .await;
    c.notification("turn/completed").await;
    // The last subscriber leaves: the thread unloads.
    let left = c
        .ok("thread/unsubscribe", json!({"threadId": thread}))
        .await;
    assert_eq!(left["status"], json!("unsubscribed"));

    let switched = c
        .ok(
            "thread/resume",
            json!({"threadId": thread, "model": "quick"}),
        )
        .await;
    assert_eq!(switched["model"], json!("second"));
    assert_eq!(switched["reasoningEffort"], json!("minimal"));
    c.ok("thread/unsubscribe", json!({"threadId": thread}))
        .await;

    let kept = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(kept["model"], json!("second"));
    assert_eq!(kept["reasoningEffort"], json!("minimal"));
}

/// Two tool calls in one message: interrupting during the first approval
/// must not leave the second one asking (and the interrupt hanging).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_with_two_pending_tool_calls_does_not_hang() {
    let s = setup(true);
    s.faux.set_responses(vec![
        FauxResponseStep::Message(faux_assistant_message(
            vec![
                faux_tool_call("Shell", json!({"command": "one"}), Some("c1".into())),
                faux_tool_call("Shell", json!({"command": "two"}), Some("c2".into())),
            ],
            hoocode_ai_provider_faux::FauxMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )),
        reply("never"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let turn = start_turn(&mut c, &thread, "x").await;
    c.server_request("item/commandExecution/requestApproval")
        .await;
    c.ok(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    )
    .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("interrupted"));
    let asked: Vec<Value> = c
        .drain_backlog()
        .into_iter()
        .filter(|v| v["method"] == "item/commandExecution/requestApproval")
        .collect();
    assert!(asked.is_empty(), "asked again after interrupt: {asked:?}");
}

/// One call of a client tool, as the model sends it.
fn client_tool_call(tool: &str, arguments: Value) -> FauxResponseStep {
    FauxResponseStep::Message(faux_assistant_message(
        vec![faux_tool_call(tool, arguments, Some("call-1".into()))],
        hoocode_ai_provider_faux::FauxMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    ))
}

fn task_start_tool() -> Value {
    json!([{"type": "function", "name": "task_start", "description": "Start a task",
        "inputSchema": {"type": "object", "properties": {"title": {"type": "string"}}}}])
}

async fn start_thread_with_tools(client: &mut Client) -> String {
    let result = client
        .ok("thread/start", json!({"dynamicTools": task_start_tool()}))
        .await;
    let id = result["thread"]["id"].as_str().unwrap().to_string();
    client.notification("thread/started").await;
    id
}

fn dynamic_item(completed: &Value) -> Value {
    completed["turn"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "dynamicToolCall")
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_tool_call_goes_to_the_client_and_its_answer_is_the_result() {
    // The asking mode: a client's tool is never gated, so no approval comes first.
    let s = setup(true);
    s.faux.set_responses(vec![
        client_tool_call("task_start", json!({"title": "Fix login"})),
        reply("started"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread_with_tools(&mut c).await;
    let turn = start_turn(&mut c, &thread, "start a task").await;

    let request = c.server_request("item/tool/call").await;
    assert_eq!(
        request["params"],
        json!({"threadId": thread, "turnId": turn, "callId": "call-1", "namespace": null,
            "tool": "task_start", "arguments": {"title": "Fix login"}})
    );
    let started = c
        .next_where("dynamic item/started", |v| {
            v["method"] == "item/started" && v["params"]["item"]["type"] == "dynamicToolCall"
        })
        .await;
    assert_eq!(
        started["params"]["item"]["origin"],
        json!({"kind": "client", "client": "test"})
    );
    c.send(json!({"id": request["id"], "result": {
        "contentItems": [{"type": "inputText", "text": "task t1 started"}], "success": true}}))
        .await;

    let resolved = c.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], request["id"]);
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let item = dynamic_item(&completed);
    assert_eq!(item["status"], json!("completed"));
    assert_eq!(
        item["contentItems"],
        json!([{"type": "inputText", "text": "task t1 started"}])
    );
    assert!(
        !c.drain_backlog()
            .iter()
            .any(|v| v["method"] == "item/commandExecution/requestApproval"),
        "a client tool is not gated"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_client_tool_call_fails_the_item_and_the_turn_goes_on() {
    let s = setup(false);
    s.faux.set_responses(vec![
        client_tool_call("task_start", json!({"title": "x"})),
        reply("it failed"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread_with_tools(&mut c).await;
    start_turn(&mut c, &thread, "x").await;
    let request = c.server_request("item/tool/call").await;
    c.send(json!({"id": request["id"], "result": {
        "contentItems": [{"type": "inputText", "text": "no such channel"}], "success": false}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let item = dynamic_item(&completed);
    assert_eq!(item["status"], json!("failed"));
    assert_eq!(item["success"], json!(false));
    assert_eq!(
        item["contentItems"],
        json!([{"type": "inputText", "text": "no such channel"}])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_or_taken_client_tool_names_are_rejected() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    for name in ["Shell", "has space"] {
        let response = c
            .call(
                "thread/start",
                json!({"dynamicTools": [{"name": name, "inputSchema": {"type": "object"}}]}),
            )
            .await;
        assert_eq!(
            response["error"]["code"],
            json!(-32602),
            "{name}: {response}"
        );
    }
    let loaded = c.ok("thread/loaded/list", json!({})).await;
    assert_eq!(loaded["data"], json!([]), "a rejected thread is not kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_ends_an_open_client_tool_call_and_a_resume_replays_it() {
    let s = setup(false);
    s.faux.set_responses(vec![
        client_tool_call("task_start", json!({"title": "x"})),
        reply("never"),
    ]);
    let mut a = Client::connect(&s.server);
    a.initialize().await;
    let thread = start_thread_with_tools(&mut a).await;
    let turn = start_turn(&mut a, &thread, "x").await;
    let first = a.server_request("item/tool/call").await;

    let mut b = Client::connect(&s.server);
    b.initialize().await;
    b.ok("thread/resume", json!({"threadId": thread})).await;
    let replayed = b.server_request("item/tool/call").await;
    assert_eq!(replayed["id"], first["id"]);

    a.ok(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    )
    .await;
    let resolved = a.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], first["id"]);
    let completed = a.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("interrupted"));
}

/// The model's `AskUserQuestion` with one question: a recommended option and a free answer.
fn ask_call() -> FauxResponseStep {
    client_tool_call(
        "AskUserQuestion",
        json!({"questions": [{"question": "Which database?", "detail": "Both work.",
            "options": [{"label": "Postgres", "recommended": true},
                {"label": "SQLite", "description": "One file"}],
            "allow_custom": true}]}),
    )
}

/// A client that answers questions, on a new thread.
async fn asking_client(s: &Setup) -> (Client, String) {
    let mut c = Client::connect(&s.server);
    c.initialize_with(json!({"experimentalApi": true, "requestUserInput": true}))
        .await;
    let thread = start_thread(&mut c).await;
    (c, thread)
}

fn item_text(completed: &Value) -> String {
    dynamic_item(completed)["contentItems"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_goes_to_a_client_that_answers_questions_and_its_answer_is_the_result() {
    let s = setup(false);
    s.faux
        .set_responses(vec![ask_call(), reply("going with it")]);
    let (mut c, thread) = asking_client(&s).await;
    let turn = start_turn(&mut c, &thread, "set up storage").await;

    let request = c.server_request("item/tool/requestUserInput").await;
    assert_eq!(
        request["params"],
        json!({"threadId": thread, "turnId": turn, "itemId": "call-1", "isBlocking": true,
            "autoResolutionMs": null,
            "questions": [{"id": "q0", "header": "Which database?",
                "question": "Which database?\n\nBoth work.", "isOther": true, "isSecret": false,
                "options": [{"label": "Postgres", "description": "", "recommended": true},
                    {"label": "SQLite", "description": "One file"}]}]})
    );
    c.next_where("waitingOnUserInput", |v| {
        v["method"] == "thread/status/changed"
            && v["params"]["status"]["activeFlags"]
                .as_array()
                .is_some_and(|f| f.contains(&json!("waitingOnUserInput")))
    })
    .await;
    c.send(json!({"id": request["id"], "result": {"answers": {"q0": {"answers": ["SQLite"]}}}}))
        .await;

    let resolved = c.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], request["id"]);
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    let item = dynamic_item(&completed);
    assert_eq!(item["tool"], json!("AskUserQuestion"));
    assert!(item_text(&completed).contains("→ SQLite"), "{item}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_answer_or_an_error_skips_the_question() {
    let s = setup(false);
    s.faux.set_responses(vec![
        ask_call(),
        reply("skipped once"),
        ask_call(),
        reply("skipped twice"),
    ]);
    let (mut c, thread) = asking_client(&s).await;
    for answer in [
        json!({"result": {"answers": {}}}),
        json!({"error": {"code": -32000, "message": "closed"}}),
    ] {
        start_turn(&mut c, &thread, "ask").await;
        let request = c.server_request("item/tool/requestUserInput").await;
        let mut message = answer.clone();
        message["id"] = request["id"].clone();
        c.send(message).await;
        let completed = c.notification("turn/completed").await;
        assert!(
            item_text(&completed).starts_with("Skipped by user"),
            "{answer}: {completed}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_that_does_not_answer_questions_is_never_asked() {
    let s = setup(false);
    s.faux
        .set_responses(vec![ask_call(), reply("my best guess")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    start_turn(&mut c, &thread, "ask").await;
    let completed = c.notification("turn/completed").await;
    assert!(
        item_text(&completed).contains("no interactive UI"),
        "{completed}"
    );
    assert!(
        !c.drain_backlog()
            .iter()
            .any(|v| v["method"] == "item/tool/requestUserInput"),
        "no question is sent"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_ends_an_open_question() {
    let s = setup(false);
    s.faux.set_responses(vec![ask_call(), reply("never")]);
    let (mut c, thread) = asking_client(&s).await;
    let turn = start_turn(&mut c, &thread, "ask").await;
    let request = c.server_request("item/tool/requestUserInput").await;
    c.ok(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    )
    .await;
    let resolved = c.notification("serverRequest/resolved").await;
    assert_eq!(resolved["requestId"], request["id"]);
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("interrupted"));
}

fn write_call(path: &str) -> FauxResponseStep {
    client_tool_call("Write", json!({"path": path, "content": "x"}))
}

async fn start_thread_with(client: &mut Client, params: Value) -> (String, Value) {
    let result = client.ok("thread/start", params).await;
    let id = result["thread"]["id"].as_str().unwrap().to_string();
    client.notification("thread/started").await;
    (id, result)
}

fn file_change(completed: &Value) -> Value {
    completed["turn"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "fileChange")
        .unwrap_or_else(|| panic!("no fileChange item: {completed}"))
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thread_start_takes_and_reports_the_approval_policy_and_sandbox() {
    let s = setup(false);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (_, plain) = start_thread_with(&mut c, json!({})).await;
    assert_eq!(plain["approvalPolicy"], json!("on-request"));
    assert_eq!(plain["sandbox"], json!({"type": "dangerFullAccess"}));

    let (thread, set) = start_thread_with(
        &mut c,
        json!({"approvalPolicy": "untrusted", "sandbox": "workspace-write"}),
    )
    .await;
    assert_eq!(set["approvalPolicy"], json!("untrusted"));
    assert_eq!(
        set["sandbox"],
        json!({"type": "workspaceWrite", "writableRoots": [set["cwd"]], "networkAccess": true})
    );
    // A resume keeps them unless it names new ones.
    let kept = c.ok("thread/resume", json!({"threadId": thread})).await;
    assert_eq!(kept["approvalPolicy"], json!("untrusted"));
    let changed = c
        .ok(
            "thread/resume",
            json!({"threadId": thread, "approvalPolicy": "never", "sandbox": "read-only"}),
        )
        .await;
    assert_eq!(changed["approvalPolicy"], json!("never"));
    assert_eq!(
        changed["sandbox"],
        json!({"type": "readOnly", "networkAccess": true})
    );

    let loaded = c.ok("thread/loaded/list", json!({})).await;
    let before = loaded["data"].as_array().unwrap().len();
    for params in [
        json!({"approvalPolicy": {"granular": {}}}),
        json!({"approvalPolicy": "on-failure"}),
        json!({"sandbox": "full"}),
    ] {
        let response = c.call("thread/start", params.clone()).await;
        assert_eq!(
            response["error"]["code"],
            json!(-32602),
            "{params}: {response}"
        );
    }
    let loaded = c.ok("thread/loaded/list", json!({})).await;
    assert_eq!(
        loaded["data"].as_array().unwrap().len(),
        before,
        "a rejected thread is not kept"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_runs_what_the_mode_would_ask_about() {
    // The asking mode, where bash asks; `never` runs it without a request.
    let s = setup(true);
    s.faux
        .set_responses(vec![bash_call("make"), reply("built")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    start_turn(&mut c, &thread, "build").await;
    let completed = c.notification("turn/completed").await;
    let cmd = completed["turn"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "commandExecution")
        .unwrap()
        .clone();
    assert_eq!(cmd["status"], json!("completed"));
    assert_eq!(cmd["aggregatedOutput"], json!("ran make"));
    assert!(
        !c.drain_backlog()
            .iter()
            .any(|v| v["method"] == "item/commandExecution/requestApproval"),
        "never asks nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_still_blocks_a_change_to_the_project_config() {
    let s = setup(false);
    s.faux.set_responses(vec![
        write_call(".hoocode/hoo-config.json"),
        reply("blocked"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    start_turn(&mut c, &thread, "x").await;
    let completed = c.notification("turn/completed").await;
    assert_ne!(file_change(&completed)["status"], json!("completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn untrusted_asks_even_where_the_mode_lets_it_run() {
    // The trusting mode runs bash without asking; `untrusted` asks.
    let s = setup(false);
    s.faux.set_responses(vec![bash_call("ls"), reply("listed")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "untrusted"})).await;
    start_turn(&mut c, &thread, "list").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(request["params"]["command"], json!("ls"));
    c.send(json!({"id": request["id"], "result": {"decision": "accept"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_first_request_asks_once_then_runs() {
    // The asking mode, where bash asks: the first command asks, the second runs after the yes.
    let s = setup(true);
    s.faux.set_responses(vec![
        bash_call("make"),
        bash_call("make test"),
        reply("built and tested"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) =
        start_thread_with(&mut c, json!({"approvalPolicy": "on-first-request"})).await;
    start_turn(&mut c, &thread, "build").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(request["params"]["command"], json!("make"));
    c.send(json!({"id": request["id"], "result": {"decision": "accept"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    let ran: Vec<_> = completed["turn"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["type"] == "commandExecution")
        .map(|i| i["status"].clone())
        .collect();
    assert_eq!(ran, vec![json!("completed"), json!("completed")]);
    assert!(
        !c.drain_backlog()
            .iter()
            .any(|v| v["method"] == "item/commandExecution/requestApproval"),
        "the second command does not ask"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_first_request_asks_again_after_a_decline() {
    let s = setup(true);
    s.faux.set_responses(vec![
        bash_call("make"),
        bash_call("make test"),
        reply("stopped"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) =
        start_thread_with(&mut c, json!({"approvalPolicy": "on-first-request"})).await;
    start_turn(&mut c, &thread, "build").await;
    let first = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.send(json!({"id": first["id"], "result": {"decision": "decline"}}))
        .await;
    let second = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(second["params"]["command"], json!("make test"));
    c.send(json!({"id": second["id"], "result": {"decision": "decline"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_first_request_still_asks_for_the_project_config() {
    let s = setup(true);
    // `build` asks for Shell and for Write; `ask` denies Write outright.
    std::fs::write(
        s.dir.join(".hoocode/hoo-config.json"),
        json!({"active_mode": "build", "safe_shell": false}).to_string(),
    )
    .unwrap();
    s.faux.set_responses(vec![
        bash_call("make"),
        write_call(".hoocode/hoo-config.json"),
        reply("done"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) =
        start_thread_with(&mut c, json!({"approvalPolicy": "on-first-request"})).await;
    start_turn(&mut c, &thread, "x").await;
    let first = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    c.send(json!({"id": first["id"], "result": {"decision": "accept"}}))
        .await;
    let config = c.server_request("item/fileChange/requestApproval").await;
    c.send(json!({"id": config["id"], "result": {"decision": "decline"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_ne!(file_change(&completed)["status"], json!("completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_blocks_file_writes() {
    let s = setup(false);
    s.faux
        .set_responses(vec![write_call("notes.txt"), reply("could not")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"sandbox": "read-only"})).await;
    start_turn(&mut c, &thread, "x").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert_ne!(file_change(&completed)["status"], json!("completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_write_allows_writes_only_inside_the_cwd() {
    let s = setup(false);
    s.faux.set_responses(vec![
        write_call("notes.txt"),
        reply("wrote it"),
        write_call("../outside.txt"),
        reply("could not"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    // With `never`, so the sandbox alone decides what is written.
    let (thread, _) = start_thread_with(
        &mut c,
        json!({"sandbox": "workspace-write", "approvalPolicy": "never"}),
    )
    .await;
    start_turn(&mut c, &thread, "inside").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(file_change(&completed)["status"], json!("completed"));
    start_turn(&mut c, &thread, "outside").await;
    let completed = c.notification("turn/completed").await;
    assert_ne!(file_change(&completed)["status"], json!("completed"));
}

// ---------------------------------------------------------------------------
// The built-in Image tool: a person decides it under every policy that asks.

/// A session with the built-in `Image` tool (or `origin`) that counts its runs, in the build mode:
/// there Shell, Write and Image all ask.
fn image_setup(origin: hoocode_code_tool_api::ToolOrigin) -> (Setup, Arc<AtomicUsize>) {
    let runs = Arc::new(AtomicUsize::new(0));
    let s = setup_tools(
        false,
        Some(vec![ScopeEntry::plain("in-scope")]),
        vec![fake_image(origin, runs.clone())],
    );
    use_mode(&s, "build");
    (s, runs)
}

fn use_mode(s: &Setup, mode: &str) {
    std::fs::write(
        s.dir.join(".hoocode/hoo-config.json"),
        json!({"active_mode": mode}).to_string(),
    )
    .unwrap();
}

fn image_call(id: &str) -> FauxResponseStep {
    call_with_id("Image", id, json!({"action": "create", "prompt": "a fox"}))
}

/// The item ids of the approval requests in `messages`.
fn asked_items(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter(|v| v["method"] == "item/commandExecution/requestApproval")
        .map(|v| {
            v["params"]["itemId"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn image_under_never_is_blocked_and_nobody_is_asked() {
    let (s, runs) = image_setup(hoocode_code_tool_api::ToolOrigin::BuiltIn);
    s.faux
        .set_responses(vec![image_call("img-1"), reply("could not")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    start_turn(&mut c, &thread, "draw").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert!(
        asked_items(&c.drain_backlog()).is_empty(),
        "never asks nobody"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0, "the image did not run");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn image_under_never_runs_when_auto_allow_names_it() {
    let (s, runs) = image_setup(hoocode_code_tool_api::ToolOrigin::BuiltIn);
    use_mode(&s, "images");
    s.faux
        .set_responses(vec![image_call("img-1"), reply("drawn")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    start_turn(&mut c, &thread, "draw").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert!(asked_items(&c.drain_backlog()).is_empty());
    assert_eq!(runs.load(Ordering::SeqCst), 1, "auto_allow lets it run");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_first_request_still_asks_for_image_after_a_yes_to_shell() {
    let (s, runs) = image_setup(hoocode_code_tool_api::ToolOrigin::BuiltIn);
    s.faux
        .set_responses(vec![bash_call("make"), image_call("img-1"), reply("done")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) =
        start_thread_with(&mut c, json!({"approvalPolicy": "on-first-request"})).await;
    start_turn(&mut c, &thread, "build").await;
    let shell = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(shell["params"]["itemId"], json!("call-1"));
    c.send(json!({"id": shell["id"], "result": {"decision": "accept"}}))
        .await;
    let image = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(image["params"]["itemId"], json!("img-1"));
    c.send(json!({"id": image["id"], "result": {"decision": "accept"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_first_request_a_yes_to_image_lets_shell_run_without_asking() {
    let (s, runs) = image_setup(hoocode_code_tool_api::ToolOrigin::BuiltIn);
    s.faux
        .set_responses(vec![image_call("img-1"), bash_call("make"), reply("done")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) =
        start_thread_with(&mut c, json!({"approvalPolicy": "on-first-request"})).await;
    start_turn(&mut c, &thread, "build").await;
    let image = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(image["params"]["itemId"], json!("img-1"));
    c.send(json!({"id": image["id"], "result": {"decision": "accept"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert!(
        !asked_items(&c.drain_backlog()).contains(&"call-1".to_string()),
        "the yes to Image covers Shell"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_for_session_on_image_holds_for_this_thread_and_this_mode() {
    let (s, runs) = image_setup(hoocode_code_tool_api::ToolOrigin::BuiltIn);
    s.faux.set_responses(vec![
        image_call("img-1"),
        reply("one"),
        image_call("img-2"),
        reply("two"),
        image_call("img-3"),
        reply("three"),
        image_call("img-4"),
        reply("four"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (a, _) = start_thread_with(&mut c, json!({})).await;

    // Thread A, build mode: asked, then accepted for the session.
    start_turn(&mut c, &a, "one").await;
    let first = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(first["params"]["itemId"], json!("img-1"));
    c.send(json!({"id": first["id"], "result": {"decision": "acceptForSession"}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));

    // Thread A again, same mode: not asked.
    start_turn(&mut c, &a, "two").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert!(
        asked_items(&c.drain_backlog()).is_empty(),
        "the grant holds"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2);

    // Thread B: its own grant, so asked.
    let (b, _) = start_thread_with(&mut c, json!({})).await;
    start_turn(&mut c, &b, "three").await;
    let third = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(third["params"]["itemId"], json!("img-3"));
    c.send(json!({"id": third["id"], "result": {"decision": "accept"}}))
        .await;
    c.notification("turn/completed").await;

    // Thread A in another mode: asked again.
    use_mode(&s, "trusting");
    start_turn(&mut c, &a, "four").await;
    let fourth = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(fourth["params"]["itemId"], json!("img-4"));
    c.send(json!({"id": fourth["id"], "result": {"decision": "accept"}}))
        .await;
    c.notification("turn/completed").await;
    assert_eq!(runs.load(Ordering::SeqCst), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_blocks_image_and_workspace_write_lets_it_ask() {
    let (s, runs) = image_setup(hoocode_code_tool_api::ToolOrigin::BuiltIn);
    s.faux.set_responses(vec![
        image_call("img-r"),
        reply("could not"),
        image_call("img-w"),
        reply("made it"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (read_only, _) = start_thread_with(&mut c, json!({"sandbox": "read-only"})).await;
    start_turn(&mut c, &read_only, "x").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert!(
        asked_items(&c.drain_backlog()).is_empty(),
        "blocked, not asked"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    let (writable, _) = start_thread_with(&mut c, json!({"sandbox": "workspace-write"})).await;
    start_turn(&mut c, &writable, "y").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    assert_eq!(request["params"]["itemId"], json!("img-w"));
    c.send(json!({"id": request["id"], "result": {"decision": "accept"}}))
        .await;
    c.notification("turn/completed").await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_mcp_tool_named_image_is_not_the_image_tool() {
    let origin = hoocode_code_tool_api::ToolOrigin::Mcp {
        server: "art".into(),
        tool: "Image".into(),
        plugin: None,
    };
    let runs = Arc::new(AtomicUsize::new(0));
    let s = setup_tools(
        false,
        Some(vec![ScopeEntry::plain("in-scope")]),
        vec![fake_image(origin, runs.clone())],
    );
    use_mode(&s, "build");
    s.faux
        .set_responses(vec![image_call("img-m"), reply("drawn")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    start_turn(&mut c, &thread, "draw").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    assert!(asked_items(&c.drain_backlog()).is_empty());
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "the MCP tool runs as before"
    );
}

// ---------------------------------------------------------------------------
// Run states: one word per thread and tool item (`RunState`).

/// The `state` of each `thread/status/changed` in `messages`, in order.
fn status_states(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter(|v| v["method"] == "thread/status/changed")
        .map(|v| v["params"]["state"].as_str().unwrap_or("null").to_string())
        .collect()
}

/// Wait for the `thread/status/changed` that carries `state`.
async fn wait_for_state(c: &mut Client, state: &'static str) -> Value {
    c.next_where(state, move |v| {
        v["method"] == "thread/status/changed" && v["params"]["state"] == state
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thread_goes_todo_running_waiting_running_done() {
    let s = setup(true);
    s.faux.set_responses(vec![bash_call("make"), reply("made")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let read = c.ok("thread/read", json!({"threadId": thread})).await;
    assert_eq!(read["thread"]["state"], json!("todo"));

    start_turn(&mut c, &thread, "build").await;
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    let read = c.ok("thread/read", json!({"threadId": thread})).await;
    assert_eq!(read["thread"]["state"], json!("waiting"));
    c.send(json!({"id": request["id"], "result": {"decision": "accept"}}))
        .await;
    let done = wait_for_state(&mut c, "done").await;
    assert_eq!(done["params"]["status"]["type"], json!("idle"));
    let before = c.drain_backlog();
    assert_eq!(
        status_states(&before),
        ["running", "waiting", "running"],
        "{before:#?}"
    );
    let started = before
        .iter()
        .find(|v| {
            v["method"] == "item/started" && v["params"]["item"]["type"] == "commandExecution"
        })
        .expect("the command started");
    assert_eq!(started["params"]["item"]["state"], json!("running"));
    let read = c.ok("thread/read", json!({"threadId": thread})).await;
    assert_eq!(read["thread"]["state"], json!("done"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_stops_the_thread_and_an_error_fails_it() {
    let s = setup(true);
    s.faux.set_responses(vec![
        bash_call("sleep 100"),
        FauxResponseStep::Message(faux_assistant_message(
            "",
            hoocode_ai_provider_faux::FauxMessageOptions {
                stop_reason: Some(StopReason::Error),
                error_message: Some("boom".into()),
                ..Default::default()
            },
        )),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let thread = start_thread(&mut c).await;
    let turn = start_turn(&mut c, &thread, "wait").await;
    c.server_request("item/commandExecution/requestApproval")
        .await;
    c.ok(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    )
    .await;
    wait_for_state(&mut c, "stopped").await;
    c.drain_backlog();

    start_turn(&mut c, &thread, "try again").await;
    let failed = wait_for_state(&mut c, "failed").await;
    assert_eq!(failed["params"]["status"]["type"], json!("idle"));
    let read = c.ok("thread/read", json!({"threadId": thread})).await;
    assert_eq!(read["thread"]["state"], json!("failed"));
}

/// One tool call with its own call id.
fn call_with_id(tool: &str, id: &str, arguments: Value) -> FauxResponseStep {
    FauxResponseStep::Message(faux_assistant_message(
        vec![faux_tool_call(tool, arguments, Some(id.into()))],
        hoocode_ai_provider_faux::FauxMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    ))
}

fn todo_call(id: &str, todos: Value) -> FauxResponseStep {
    call_with_id("TodoWrite", id, json!({ "todos": todos }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_todo_write_sends_the_plan_and_a_resume_during_the_turn_gets_it() {
    let s = setup(false);
    s.faux.set_responses(vec![
        todo_call(
            "plan-1",
            json!([
                {"content": "Read the spec", "status": "in_progress", "activeForm": "Reading"},
                {"content": "Write the code", "status": "pending"}
            ]),
        ),
        todo_call(
            "plan-2",
            json!([
                {"content": "Read the spec", "status": "completed"},
                {"content": "Write the code", "status": "in_progress"}
            ]),
        ),
        // A bad status: TodoWrite fails and the plan stays as it was.
        todo_call("plan-3", json!([{"content": "x", "status": "later"}])),
        // The turn waits on the client here, so a second client can join.
        client_tool_call("task_start", json!({"title": "Fix login"})),
        reply("done"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(
        &mut c,
        json!({"approvalPolicy": "never", "dynamicTools": task_start_tool()}),
    )
    .await;
    let turn = start_turn(&mut c, &thread, "plan it").await;
    let first = c.notification("turn/plan/updated").await;
    assert_eq!(
        first,
        json!({"threadId": thread, "turnId": turn, "explanation": null, "plan": [
            {"step": "Read the spec", "status": "inProgress"},
            {"step": "Write the code", "status": "pending"}
        ]})
    );
    let second = c.notification("turn/plan/updated").await;
    assert_eq!(second["plan"][0]["status"], json!("completed"));
    assert_eq!(second["plan"][1]["status"], json!("inProgress"));
    let call = c.server_request("item/tool/call").await;
    assert!(
        !c.drain_backlog()
            .iter()
            .any(|v| v["method"] == "turn/plan/updated"),
        "a failed TodoWrite sends no plan"
    );

    // A client that resumes mid-turn gets the open call and the latest plan.
    let mut late = Client::connect(&s.server);
    late.initialize().await;
    late.ok("thread/resume", json!({"threadId": thread})).await;
    late.server_request("item/tool/call").await;
    let replayed = late.notification("turn/plan/updated").await;
    assert_eq!(replayed, second);

    c.send(json!({"id": call["id"], "result": {"contentItems": [{"type": "inputText", "text": "started"}], "success": true}}))
        .await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], json!("completed"));
    // Idle, the finished turn's plan is still replayed, under its rebuilt turn id.
    let mut after = Client::connect(&s.server);
    after.initialize().await;
    let resumed = after.ok("thread/resume", json!({"threadId": thread})).await;
    let kept = after.notification("turn/plan/updated").await;
    assert_eq!(kept["turnId"], resumed["thread"]["turns"][0]["id"]);
    assert_eq!(kept["plan"], second["plan"]);
}

/// The `turn/plan/updated` messages a fresh client gets after resuming `thread`, with the
/// resume response.
async fn replayed_plans(s: &Setup, thread: &str) -> (Value, Vec<Value>) {
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let resumed = c.ok("thread/resume", json!({"threadId": thread})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let plans = c
        .drain_backlog()
        .into_iter()
        .filter(|v| v["method"] == "turn/plan/updated")
        .map(|v| v["params"].clone())
        .collect();
    (resumed, plans)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_replays_each_turns_last_plan_oldest_first() {
    let s = setup(false);
    s.faux.set_responses(vec![
        todo_call(
            "t1-a",
            json!([{"content": "First turn", "status": "in_progress"}]),
        ),
        // A second TodoWrite in the same turn replaces that turn's plan.
        todo_call(
            "t1-b",
            json!([{"content": "First turn", "status": "completed"}]),
        ),
        reply("one done"),
        todo_call(
            "t2-a",
            json!([
                {"content": "Second turn", "status": "completed"},
                {"content": "Wrap up", "status": "pending"}
            ]),
        ),
        reply("two done"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    start_turn(&mut c, &thread, "first").await;
    c.notification("turn/completed").await;
    start_turn(&mut c, &thread, "second").await;
    c.notification("turn/completed").await;

    let (resumed, plans) = replayed_plans(&s, &thread).await;
    let turns = resumed["thread"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2, "{resumed}");
    assert_eq!(
        plans,
        vec![
            json!({"threadId": thread, "turnId": turns[0]["id"], "explanation": null, "plan": [
                {"step": "First turn", "status": "completed"}
            ]}),
            json!({"threadId": thread, "turnId": turns[1]["id"], "explanation": null, "plan": [
                {"step": "Second turn", "status": "completed"},
                {"step": "Wrap up", "status": "pending"}
            ]}),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_mid_turn_replays_earlier_plans_then_the_running_turns_latest() {
    let s = setup(false);
    s.faux.set_responses(vec![
        todo_call("t1", json!([{"content": "Earlier", "status": "completed"}])),
        reply("one done"),
        todo_call("t2-a", json!([{"content": "Now", "status": "pending"}])),
        todo_call("t2-b", json!([{"content": "Now", "status": "in_progress"}])),
        // The turn waits on the client here.
        client_tool_call("task_start", json!({"title": "Fix login"})),
        reply("two done"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(
        &mut c,
        json!({"approvalPolicy": "never", "dynamicTools": task_start_tool()}),
    )
    .await;
    start_turn(&mut c, &thread, "first").await;
    c.notification("turn/completed").await;
    let running = start_turn(&mut c, &thread, "second").await;
    let call = c.server_request("item/tool/call").await;

    let (resumed, plans) = replayed_plans(&s, &thread).await;
    let turns = resumed["thread"]["turns"].as_array().unwrap();
    let ids: Vec<&Value> = plans.iter().map(|p| &p["turnId"]).collect();
    assert_eq!(ids, [&turns[0]["id"], &json!(running)]);
    assert_eq!(plans[0]["plan"][0]["step"], json!("Earlier"));
    assert_eq!(plans[1]["plan"][0]["status"], json!("inProgress"));

    c.send(json!({"id": call["id"], "result": {"contentItems": [{"type": "inputText", "text": "started"}], "success": true}}))
        .await;
    c.notification("turn/completed").await;
}

fn result_files(turn: &Value) -> Vec<Value> {
    turn["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["type"] == "resultFile")
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_ends_with_one_result_file_item_per_file_it_wrote() {
    let s = setup(false);
    let cwd = s._temp.path().canonicalize().unwrap();
    // The fake Write writes nothing, so the files are put in place here.
    std::fs::write(
        cwd.join("notes.md"),
        "Intro\n\n## Weekly notes ##\n\ntext\n",
    )
    .unwrap();
    std::fs::write(cwd.join("chart.png"), [0u8; 4]).unwrap();
    s.faux.set_responses(vec![
        call_with_id("Write", "w1", json!({"path": "notes.md", "content": "x"})),
        call_with_id("Write", "w2", json!({"path": "chart.png", "content": "x"})),
        // Written twice: one item.
        call_with_id("Write", "w3", json!({"path": "notes.md", "content": "y"})),
        // Gone by the end of the turn: no item.
        call_with_id(
            "Write",
            "w4",
            json!({"path": "scratch.txt", "content": "x"}),
        ),
        reply("wrote them"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    let turn = start_turn(&mut c, &thread, "write").await;
    let completed = c.notification("turn/completed").await;
    let files = result_files(&completed["turn"]);
    let notes = cwd.join("notes.md").to_string_lossy().into_owned();
    let chart = cwd.join("chart.png").to_string_lossy().into_owned();
    assert_eq!(
        files,
        vec![
            json!({"type": "resultFile", "id": format!("{turn}-file-0"), "path": notes,
                   "kind": "markdown", "title": "Weekly notes"}),
            json!({"type": "resultFile", "id": format!("{turn}-file-1"), "path": chart,
                   "kind": "image", "title": "chart.png"}),
        ]
    );
    // Each was also sent as item/started and item/completed, before turn/completed.
    let backlog = c.drain_backlog();
    for method in ["item/started", "item/completed"] {
        let sent = backlog
            .iter()
            .filter(|v| v["method"] == method && v["params"]["item"]["type"] == "resultFile")
            .count();
        assert_eq!(sent, 2, "{method}");
    }

    // A read rebuilds them from the saved session, with the same titles.
    let read = c
        .ok(
            "thread/read",
            json!({"threadId": thread, "includeTurns": true}),
        )
        .await;
    let rebuilt = result_files(&read["thread"]["turns"][0]);
    assert_eq!(rebuilt.len(), 2, "{read}");
    assert_eq!(rebuilt[0]["title"], json!("Weekly notes"));
    assert_eq!(rebuilt[1]["path"], json!(chart));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_or_blocked_write_is_not_a_result_file() {
    let s = setup(false);
    let cwd = s._temp.path().canonicalize().unwrap();
    std::fs::write(cwd.join("notes.txt"), "x").unwrap();
    s.faux
        .set_responses(vec![write_call("notes.txt"), reply("could not")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"sandbox": "read-only"})).await;
    start_turn(&mut c, &thread, "x").await;
    let completed = c.notification("turn/completed").await;
    assert!(result_files(&completed["turn"]).is_empty(), "{completed}");
}

/// A reply that records the system prompt the model was given.
fn reply_seeing(text: &'static str, seen: Arc<std::sync::Mutex<Vec<String>>>) -> FauxResponseStep {
    FauxResponseStep::factory(move |context, _options, _state, _model| {
        seen.lock().unwrap().push(context.system_prompt.clone());
        Ok(faux_assistant_message(text, Default::default()))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn developer_instructions_reach_the_model_and_a_resume_replaces_them() {
    let s = setup(false);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    s.faux
        .set_responses(vec![reply_seeing("one", seen.clone())]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let result = c
        .ok(
            "thread/start",
            json!({"developerInstructions": "Plan with TodoWrite before any other tool."}),
        )
        .await;
    let thread = result["thread"]["id"].as_str().unwrap().to_string();
    c.notification("thread/started").await;
    start_turn(&mut c, &thread, "hi").await;
    c.notification("turn/completed").await;

    s.faux
        .set_responses(vec![reply_seeing("two", seen.clone())]);
    c.ok(
        "thread/resume",
        json!({"threadId": thread, "developerInstructions": "Answer in one line."}),
    )
    .await;
    start_turn(&mut c, &thread, "again").await;
    c.notification("turn/completed").await;

    // A resume without them keeps them; blank text removes them.
    s.faux
        .set_responses(vec![reply_seeing("three", seen.clone())]);
    c.ok("thread/resume", json!({"threadId": thread})).await;
    start_turn(&mut c, &thread, "third").await;
    c.notification("turn/completed").await;
    s.faux
        .set_responses(vec![reply_seeing("four", seen.clone())]);
    c.ok(
        "thread/resume",
        json!({"threadId": thread, "developerInstructions": "  "}),
    )
    .await;
    start_turn(&mut c, &thread, "fourth").await;
    c.notification("turn/completed").await;

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert!(seen[2].contains("Answer in one line."), "{}", seen[2]);
    assert!(!seen[3].contains("Answer in one line."), "{}", seen[3]);
    assert!(
        seen[0].contains("Plan with TodoWrite before any other tool."),
        "{}",
        seen[0]
    );
    assert!(seen[1].contains("Answer in one line."), "{}", seen[1]);
    assert!(!seen[1].contains("Plan with TodoWrite"), "{}", seen[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_replays_at_most_the_last_twenty_plans() {
    let s = setup(false);
    let mut responses = Vec::new();
    for n in 0..22 {
        responses.push(todo_call(
            &format!("t{n}"),
            json!([{"content": format!("Turn {n}"), "status": "completed"}]),
        ));
        responses.push(reply("done"));
    }
    s.faux.set_responses(responses);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
    for n in 0..22 {
        start_turn(&mut c, &thread, &format!("turn {n}")).await;
        c.notification("turn/completed").await;
    }
    let (resumed, plans) = replayed_plans(&s, &thread).await;
    let turns = resumed["thread"]["turns"].as_array().unwrap();
    assert_eq!(plans.len(), 20);
    assert_eq!(plans[0]["turnId"], turns[2]["id"]);
    assert_eq!(plans[0]["plan"][0]["step"], json!("Turn 2"));
    assert_eq!(plans[19]["plan"][0]["step"], json!("Turn 21"));
}

// ---------------------------------------------------------------------------
// The built-in Video tool: every create asks, and no answer covers the next one.

fn video_setup(mode: &str) -> (Setup, Arc<AtomicUsize>) {
    let runs = Arc::new(AtomicUsize::new(0));
    let video = ToolDefinition {
        name: "Video".into(),
        label: "Video".into(),
        ..fake_image(hoocode_code_tool_api::ToolOrigin::BuiltIn, runs.clone())
    };
    let s = setup_tools(
        false,
        Some(vec![ScopeEntry::plain("in-scope")]),
        vec![video],
    );
    use_mode(&s, mode);
    (s, runs)
}

fn video_call(id: &str) -> FauxResponseStep {
    call_with_id("Video", id, json!({"action": "create", "prompt": "a fox"}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn video_under_never_is_blocked_unless_auto_allow_names_it() {
    for (mode, ran) in [("build", 0), ("videos", 1)] {
        let (s, runs) = video_setup(mode);
        s.faux
            .set_responses(vec![video_call("vid-a"), reply("done")]);
        let mut c = Client::connect(&s.server);
        c.initialize().await;
        let (thread, _) = start_thread_with(&mut c, json!({"approvalPolicy": "never"})).await;
        start_turn(&mut c, &thread, "film").await;
        c.notification("turn/completed").await;
        assert!(asked_items(&c.drain_backlog()).is_empty(), "{mode}");
        assert_eq!(runs.load(Ordering::SeqCst), ran, "{mode}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_video_asks_after_accept_for_session_and_on_first_request() {
    let (s, runs) = video_setup("build");
    s.faux.set_responses(vec![
        bash_call("make"),
        video_call("vid-a"),
        video_call("vid-b"),
        reply("done"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) =
        start_thread_with(&mut c, json!({"approvalPolicy": "on-first-request"})).await;
    start_turn(&mut c, &thread, "film").await;
    for (item, decision) in [
        ("call-1", "accept"),
        ("vid-a", "acceptForSession"),
        ("vid-b", "accept"),
    ] {
        let asked = c
            .server_request("item/commandExecution/requestApproval")
            .await;
        assert_eq!(asked["params"]["itemId"], json!(item));
        c.send(json!({"id": asked["id"], "result": {"decision": decision}}))
            .await;
    }
    c.notification("turn/completed").await;
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

/// Read-only blocks Video before `auto_allow` or the approval policy can let it run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_blocks_video_create_and_resume() {
    let (s, runs) = video_setup("videos");
    let resume = json!({"action": "resume", "video": "vid-1"});
    s.faux.set_responses(vec![
        video_call("vid-a"),
        reply("could not"),
        call_with_id("Video", "vid-b", resume),
        reply("could not"),
    ]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, _) = start_thread_with(
        &mut c,
        json!({"sandbox": "read-only", "approvalPolicy": "never"}),
    )
    .await;
    for text in ["create", "resume"] {
        start_turn(&mut c, &thread, text).await;
        let completed = c.notification("turn/completed").await;
        assert_eq!(completed["turn"]["status"], json!("completed"));
        assert!(asked_items(&c.drain_backlog()).is_empty());
        assert_eq!(runs.load(Ordering::SeqCst), 0, "{text}");
    }
}

// ---- subagents -------------------------------------------------------------

/// A subagent's call, two levels down in the session of `file`.
fn from_subagent(run: &str, file: &str, tool: &str, input: Value) -> RelayRequest {
    RelayRequest {
        via: Some("general-purpose › explore".into()),
        run: Some(run.into()),
        task: Some("Tidy up".into()),
        session: Some(file.into()),
        call: Some("call-of-the-tree".into()),
        ..RelayRequest::own(tool, &ToolOrigin::BuiltIn, &input)
    }
}

/// Asks the server as the pool does: on a thread of its own.
fn relayed(s: &Setup, request: RelayRequest) -> tokio::task::JoinHandle<Option<String>> {
    let relay = s.server.clearance_relay();
    tokio::task::spawn_blocking(move || relay.ask(&request))
}

/// A client on a thread whose turn goes on (its own command waits for an answer): the client,
/// the thread's session file and that open request.
async fn busy_thread(s: &Setup, params: Value) -> (Client, String, Value) {
    // `build` asks for Shell and for Write.
    std::fs::write(
        s.dir.join(".hoocode/hoo-config.json"),
        json!({"active_mode": "build", "safe_shell": false}).to_string(),
    )
    .unwrap();
    s.faux.set_responses(vec![bash_call("make"), reply("done")]);
    let mut c = Client::connect(&s.server);
    c.initialize().await;
    let (thread, started) = start_thread_with(&mut c, params).await;
    let file = started["thread"]["path"].as_str().unwrap().to_string();
    start_turn(&mut c, &thread, "x").await;
    let own = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    (c, file, own)
}

async fn answer(c: &mut Client, request: &Value, decision: &str) {
    c.send(json!({"id": request["id"], "result": {"decision": decision}}))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subagents_request_names_it_and_its_answer_goes_back() {
    let s = setup(true);
    let (mut c, file, own) = busy_thread(&s, json!({})).await;
    assert!(
        own["params"].get("subagent").is_none(),
        "the thread's own call"
    );

    let asked = relayed(
        &s,
        RelayRequest {
            page: Some("https://shop.test/cart".into()),
            ..from_subagent("r2", &file, "Shell", json!({"command": "rm x"}))
        },
    );
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    let params = &request["params"];
    assert_eq!(params["command"], "rm x");
    assert_eq!(params["itemId"], "call-of-the-tree");
    assert_eq!(params["page"], "https://shop.test/cart");
    assert_eq!(
        params["subagent"],
        json!({"id": "r2", "name": "explore", "path": ["general-purpose", "explore"],
               "task": "Tidy up", "depth": 2})
    );
    answer(&mut c, &request, "accept").await;
    assert_eq!(asked.await.unwrap(), None);

    let declined = relayed(
        &s,
        from_subagent("r2", &file, "Shell", json!({"command": "rm y"})),
    );
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    answer(&mut c, &request, "decline").await;
    assert!(declined.await.unwrap().is_some());

    // A session that has no thread here (it was closed) has nobody to ask.
    let gone = from_subagent("r9", "/no/such.jsonl", "Shell", json!({"command": "ls"}));
    let reason = relayed(&s, gone).await.unwrap().unwrap();
    assert!(reason.contains("no longer open"), "{reason}");

    answer(&mut c, &own, "accept").await;
    let completed = c.notification("turn/completed").await;
    assert_eq!(completed["turn"]["status"], "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn for_this_session_answers_the_open_requests_of_the_same_tool_and_no_others() {
    let s = setup(true);
    let (mut c, file, own) = busy_thread(&s, json!({})).await;
    // The turn goes on after its command: it asks to write next.
    s.faux
        .set_responses(vec![write_call("own.txt"), reply("done")]);
    let shell = relayed(
        &s,
        from_subagent("r1", &file, "Shell", json!({"command": "rm x"})),
    );
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    let write = relayed(
        &s,
        from_subagent(
            "r2",
            &file,
            "Write",
            json!({"path": "a.txt", "content": ""}),
        ),
    );
    let writes = c.server_request("item/fileChange/requestApproval").await;

    // Yes to every Shell call: the thread's own command, still open, runs too.
    answer(&mut c, &request, "acceptForSession").await;
    assert_eq!(shell.await.unwrap(), None);
    let id = own["id"].clone();
    c.next_where("its own request to close", move |v| {
        v["method"] == "serverRequest/resolved" && v["params"]["requestId"] == id
    })
    .await;
    let again = from_subagent("r3", &file, "Shell", json!({"command": "rm z"}));
    assert_eq!(relayed(&s, again).await.unwrap(), None, "no more questions");
    assert!(!write.is_finished(), "a yes to Shell is no yes to Write");
    answer(&mut c, &writes, "accept").await;
    assert_eq!(write.await.unwrap(), None);
    let own_write = c.server_request("item/fileChange/requestApproval").await;
    answer(&mut c, &own_write, "accept").await;
    c.notification("turn/completed").await;
}

/// hoocode's own project config is a person's to change, every time, whoever asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn for_this_session_on_write_never_covers_the_project_config() {
    let s = setup(true);
    let (mut c, file, own) = busy_thread(&s, json!({})).await;
    let write =
        |path: &str| from_subagent("r1", &file, "Write", json!({"path": path, "content": "{}"}));
    let config = relayed(&s, write(".hoocode/hoo-config.json"));
    let config_request = c.server_request("item/fileChange/requestApproval").await;
    let plain = relayed(&s, write("a.txt"));
    let request = c.server_request("item/fileChange/requestApproval").await;
    answer(&mut c, &request, "acceptForSession").await;
    assert_eq!(plain.await.unwrap(), None);
    assert_eq!(relayed(&s, write("b.txt")).await.unwrap(), None);
    assert!(
        !config.is_finished(),
        "the config write is asked on its own"
    );
    answer(&mut c, &config_request, "acceptForSession").await;
    assert_eq!(config.await.unwrap(), None);

    let later = relayed(&s, write(".hoocode/hoo-config.json"));
    let request = c.server_request("item/fileChange/requestApproval").await;
    answer(&mut c, &request, "decline").await;
    assert!(later.await.unwrap().is_some());
    answer(&mut c, &own, "accept").await;
    c.notification("turn/completed").await;
}

/// Only the subagent that asks is `waiting`. A client that joins gets the list as it stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_subagents_list_says_who_waits_and_a_resume_replays_it() {
    let s = setup(true);
    let (mut c, file, own) = busy_thread(&s, json!({})).await;
    let agent = |id: &str, parent: Option<&str>, depth| Subagent {
        id: id.into(),
        parent_id: parent.map(str::to_string),
        item_id: Some("call-of-the-tree".into()),
        name: "explore".into(),
        task: "Tidy up".into(),
        depth,
        state: RunState::Running,
        activity: Some("thinking".into()),
        model: None,
        started_at_ms: 1,
        ended_at_ms: None,
    };
    let waiting = |v: &Value| -> Vec<String> {
        let list = v["subagents"].as_array().unwrap();
        list.iter()
            .filter(|a| a["state"] == "waiting")
            .map(|a| a["id"].as_str().unwrap().to_string())
            .collect()
    };
    *s.subagents.lock().unwrap() = vec![agent("r1", None, 1)];
    s.server.subagents_changed();
    let update = c.notification("turn/subagents/updated").await;
    assert_eq!(
        update["subagents"][0],
        json!({"id": "r1", "parentId": null, "itemId": "call-of-the-tree", "name": "explore",
               "task": "Tidy up", "depth": 1, "state": "running", "activity": "thinking",
               "model": null, "startedAtMs": 1, "endedAtMs": null})
    );

    // r2 asks before its own row is here. Nobody waits in its place, and then it does.
    let asked = relayed(
        &s,
        from_subagent("r2", &file, "Shell", json!({"command": "rm x"})),
    );
    let request = c
        .server_request("item/commandExecution/requestApproval")
        .await;
    *s.subagents.lock().unwrap() = vec![agent("r1", None, 1), agent("r2", Some("r1"), 2)];
    s.server.subagents_changed();
    let update = c.notification("turn/subagents/updated").await;
    assert_eq!(waiting(&update), ["r2"]);
    // Nothing new, nothing said.
    s.server.subagents_changed();

    let mut joined = Client::connect(&s.server);
    joined.initialize().await;
    let thread = request["params"]["threadId"].clone();
    joined
        .ok("thread/resume", json!({"threadId": thread}))
        .await;
    let replayed = joined.notification("turn/subagents/updated").await;
    assert_eq!(replayed, update);

    answer(&mut c, &request, "accept").await;
    assert_eq!(asked.await.unwrap(), None);
    let update = c.notification("turn/subagents/updated").await;
    assert!(waiting(&update).is_empty(), "{update}");

    // How they ended is told before the turn's end.
    let mut done = agent("r1", None, 1);
    done.state = RunState::Done;
    *s.subagents.lock().unwrap() = vec![done];
    answer(&mut c, &own, "accept").await;
    c.notification("turn/completed").await;
    let last = c.notification("turn/subagents/updated").await;
    assert_eq!(last["subagents"][0]["state"], "done");
}

/// A subagent is bound by the thread's own limits, not only by the mode.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_only_thread_blocks_a_subagents_write() {
    let s = setup(true);
    let (mut c, file, own) = busy_thread(&s, json!({"sandbox": "read-only"})).await;
    let write = from_subagent(
        "r1",
        &file,
        "Write",
        json!({"path": "a.txt", "content": ""}),
    );
    let reason = relayed(&s, write).await.unwrap().unwrap();
    assert!(reason.contains("read-only"), "{reason}");
    answer(&mut c, &own, "accept").await;
    c.notification("turn/completed").await;
}
