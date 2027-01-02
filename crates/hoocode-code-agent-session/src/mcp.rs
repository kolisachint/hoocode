//! MCP servers for one session (`docs/design/mcp.md`).
//!
//! The hub reads the `mcp.json` sources and the trust store (`hoocode-code-mcp`), starts the
//! trusted servers in the background on the `hoocode-io` runtime, and turns each connected
//! server's tools into [`ToolDefinition`]s named `mcp__<server>__<tool>`. Startup never waits for
//! a server: a server that fails becomes `Failed` and its tools are simply absent.
//!
//! The hub never prompts. The interactive mode asks about [`McpHub::pending_prompts`] and calls
//! [`McpHub::grant`]; print and rpc skip untrusted servers (fail closed).
//!
//! OAuth: a Streamable HTTP server that needs a login ends up `AuthNeeded`. The interactive mode
//! starts the login with [`McpHub::login`]; the hub opens the browser, waits for the redirect and
//! reconnects the server, so its tools appear at the next turn. Nothing here logs in by itself.
//! Elicitation: a server's questions go to the [`ElicitationHandler`] the mode installs
//! ([`McpHub::set_elicitation`]); without one they are declined.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use hoocode_agent_mcp::{
    begin_login, oauth, tool_name, CallOptions, ClientOptions, DeclineAll, McpClient, McpError,
    McpServerConfig, McpTool, ToolContent, ToolOutput, ToolProgress,
};
use hoocode_agent_types::{AgentToolResult, AgentToolUpdateCallback, ToolOrigin};
use hoocode_ai_types::{AbortSignal, Content, ImageContent};
use hoocode_code_mcp::{
    discover, load_with_plugin_servers, ConfigSources, McpConfig, PluginServers, ServerState,
    Source, Transport, TrustStatus, TrustStore,
};
use hoocode_code_task_store::{ActionNotifier, RowAction, RowActions, TaskStore};
use hoocode_code_tool_api::{ToolDefinition, ToolError};
use hoocode_runtime::io_handle;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::mcp_rows::{CallTracker, CALL_KEY_PREFIX, ROW_PREFIX, SERVER_KEY_PREFIX};
pub use hoocode_agent_mcp::{ElicitationAnswer, ElicitationHandler, ElicitationRequest};
pub use hoocode_code_mcp::TrustPrompt;

/// The tools of a subagent's MCP hub without the plugin MCP tools. A subagent never exposes
/// them, whatever its tool list says (`docs/design/subagents.md`, "Never MCP plugin tools").
pub fn without_plugin_mcp_tools(tools: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
    tools
        .into_iter()
        .filter(|t| {
            !matches!(
                t.origin,
                ToolOrigin::Mcp {
                    plugin: Some(_),
                    ..
                }
            )
        })
        .collect()
}

/// How long [`McpHub::shutdown`] waits for the servers to close.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);
/// How long a login waits for the browser to reach the redirect URI.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// How long print and rpc wait, before their first prompt, for the trusted servers to finish
/// connecting. A server still connecting after this is skipped for that prompt.
pub const STARTUP_WAIT: Duration = Duration::from_secs(10);

/// Receives a line of text for the user (a login link, a notice). Called off the UI thread.
pub type Notifier = Arc<dyn Fn(String) + Send + Sync>;

/// A server's state as `/mcp` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpStatus {
    /// Trusted and starting.
    Connecting,
    Connected,
    /// The folder or plugin that declares it has no grant yet, or its grant is stale.
    NotTrusted,
    /// The server asked for a login this client cannot give.
    AuthNeeded,
    Failed(String),
    /// `"disabled": true` in its entry.
    Disabled,
}

/// One effective server, as `/mcp` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerInfo {
    pub name: String,
    /// `user`, `project` or `plugin <id>`.
    pub source: String,
    pub status: McpStatus,
    pub tool_count: usize,
}

struct Entry {
    name: String,
    source: Source,
    /// The transport with `${VAR}` expanded. `None` when expansion failed or the entry is
    /// disabled: such an entry never starts, so no unexpanded text is ever sent.
    config: Option<McpServerConfig>,
    /// The values `${VAR}` expanded to. They are secrets: a failure reason has them removed.
    secrets: Vec<String>,
    status: McpStatus,
    client: Option<McpClient>,
    tools: Vec<ToolDefinition>,
    /// The newest change of the server's own tool list that `tools` has.
    listed_change: u64,
}

#[derive(Default)]
struct HubState {
    config: McpConfig,
    entries: Vec<Entry>,
    prompts: Vec<TrustPrompt>,
    /// Bumped whenever the tool list changes.
    generation: u64,
    started: bool,
    shut_down: bool,
    /// Answers elicitation requests; `None` declines them all.
    elicitation: Option<Arc<dyn ElicitationHandler>>,
    /// Told when a server did not start or needs a login.
    notifier: Option<Notifier>,
    /// Servers with a login in progress.
    logins: Vec<String>,
}

/// The MCP servers of one session. Clones share the same servers.
#[derive(Clone)]
pub struct McpHub {
    trust_path: PathBuf,
    /// The hoocode data directory (the trust file's folder), where OAuth tokens are kept too.
    data_dir: PathBuf,
    state: Arc<Mutex<HubState>>,
    /// Signalled whenever a server finishes connecting or failing. Paired with `state`.
    changed: Arc<Condvar>,
    /// Publishes the task-panel rows of the servers and of in-flight calls.
    tracker: Arc<CallTracker>,
    /// What the servers were read from, to see on `/reload` whether it changed.
    sources: Arc<(ConfigSources, Vec<PluginServers>)>,
}

impl McpHub {
    /// The hub for a folder: the user's `mcp.json`, the folder's `.agents/mcp.json`, and the
    /// trust store in the agent directory. No plugin sources yet.
    pub fn for_folder(folder: &Path) -> Self {
        Self::for_folder_with_plugins(folder, &[])
    }

    /// [`for_folder`](Self::for_folder), plus the servers of the loaded plugins.
    pub fn for_folder_with_plugins(folder: &Path, plugin_servers: &[PluginServers]) -> Self {
        let sources = ConfigSources::new(folder.to_path_buf(), Vec::new());
        Self::load_with_plugins(&sources, plugin_servers, TrustStore::default_path())
    }

    /// Read the sources and the trust store, and mark every effective server. Nothing starts
    /// yet; call [`start`](Self::start). An unreadable trust file trusts nothing.
    pub fn load(sources: &ConfigSources, trust_path: impl Into<PathBuf>) -> Self {
        Self::load_with_plugins(sources, &[], trust_path)
    }

    /// [`load`](Self::load), plus plugin servers. A plugin server's values are not expanded:
    /// the Agent Plugins rules allow only `${PLUGIN_ROOT}` and `${PLUGIN_DATA}`, and the plugin
    /// loader has already replaced those, so no ambient variable reaches a plugin's command, env
    /// or URL.
    pub fn load_with_plugins(
        sources: &ConfigSources,
        plugin_servers: &[PluginServers],
        trust_path: impl Into<PathBuf>,
    ) -> Self {
        let trust_path = trust_path.into();
        let config = load_with_plugin_servers(sources, plugin_servers);
        let trust =
            TrustStore::load(&trust_path).unwrap_or_else(|_| TrustStore::empty(&trust_path));
        let discovery = discover(&config, &trust);
        let lookup = |name: &str| std::env::var(name).ok();
        let entries = discovery
            .servers
            .iter()
            .map(|server| {
                let status = match &server.state {
                    Some(ServerState::Disabled) => McpStatus::Disabled,
                    Some(ServerState::NotTrusted) => McpStatus::NotTrusted,
                    // discover() sets no other state; the client does.
                    Some(_) | None => McpStatus::Connecting,
                };
                // Expansion reads the environment now, after the trust check: the trust
                // fingerprint saw the text as written. A failure names the variable, not its
                // value, and the entry stays out of the start queue.
                let expanded = match server.source {
                    Source::Plugin { .. } => Ok((server.transport.clone(), Vec::new())),
                    _ => server.transport.expanded_values(&lookup),
                };
                let (config, secrets, status) = match (expanded, status) {
                    (Ok((transport, secrets)), status) => {
                        (Some(to_client_config(&transport)), secrets, status)
                    }
                    (Err(_), McpStatus::Disabled) => (None, Vec::new(), McpStatus::Disabled),
                    (Err(error), _) => (
                        None,
                        Vec::new(),
                        McpStatus::Failed(format!("mcp.json: {error}")),
                    ),
                };
                Entry {
                    name: server.name.clone(),
                    source: server.source.clone(),
                    config,
                    secrets,
                    status,
                    client: None,
                    tools: Vec::new(),
                    listed_change: 0,
                }
            })
            .collect();
        let state = HubState {
            config,
            entries,
            prompts: discovery.prompts,
            ..Default::default()
        };
        let data_dir = trust_path
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        Self {
            trust_path,
            data_dir,
            state: Arc::new(Mutex::new(state)),
            changed: Arc::new(Condvar::new()),
            tracker: Arc::new(CallTracker::default()),
            sources: Arc::new((sources.clone(), plugin_servers.to_vec())),
        }
    }

    /// Whether a new hub could do better than this one: a server failed (what stopped it may be
    /// put right by now), or an `mcp.json` changed since this hub read it. `/reload` asks.
    pub fn is_outdated(&self) -> bool {
        let (sources, plugin_servers) = &*self.sources;
        let state = lock(&self.state);
        state
            .entries
            .iter()
            .any(|entry| matches!(entry.status, McpStatus::Failed(_)))
            || state.config != load_with_plugin_servers(sources, plugin_servers)
    }

    /// Publishes this hub's rows (each server's state, and each in-flight call that runs for a
    /// second) into the task store, and lets the panel's row actions reach the hub (`Login` on a
    /// server row, `Abort` on a call row). Set it once, at attach. Store listeners must not call the
    /// hub: rows are published under the hub's lock.
    pub fn set_task_rows(&self, store: &'static TaskStore) {
        self.tracker.set_store(Some(store));
        store.set_row_actions(ROW_PREFIX, Some(Arc::new(self.clone())));
        self.publish_rows();
    }

    /// Makes the server rows match the servers' current states. Called under the hub's lock.
    fn publish_rows_locked(&self, state: &HubState) {
        let servers: Vec<McpServerInfo> = state.entries.iter().map(server_info).collect();
        self.tracker.publish_servers(&servers);
    }

    fn publish_rows(&self) {
        let state = lock(&self.state);
        self.publish_rows_locked(&state);
    }

    /// Answers the servers' elicitation requests with `handler`. Set it before
    /// [`start`](Self::start): a server that connects earlier keeps the handler it had.
    pub fn set_elicitation(&self, handler: Arc<dyn ElicitationHandler>) {
        lock(&self.state).elicitation = Some(handler);
    }

    /// Tells the user, through `notify`, when a server did not start, needs a login, or has a tool
    /// that cannot be used.
    ///
    /// Servers that have already failed by now are told at once, so a screen that comes up after
    /// [`start`](Self::start) misses none.
    pub fn set_notifier(&self, notify: impl Fn(String) + Send + Sync + 'static) {
        let notices = {
            let mut state = lock(&self.state);
            state.notifier = Some(Arc::new(notify));
            state.started.then(|| notices(&state))
        };
        self.tell(notices.unwrap_or_default());
    }

    /// Passes `notices` to the notifier, outside the hub's lock.
    fn tell(&self, notices: Vec<String>) {
        let notifier = lock(&self.state).notifier.clone();
        if let Some(notify) = notifier {
            notices.into_iter().for_each(|notice| notify(notice));
        }
    }

    /// Starts the login for the `AuthNeeded` HTTP server `name` and returns at once. In the
    /// background: the browser opens, `on_event` gets the login link (so it can be shown when the
    /// browser does not open), the redirect is awaited, and the server reconnects. `on_event` gets
    /// a final line with the outcome.
    ///
    /// Errors when the server is unknown, does not need a login, or already has one running.
    pub fn login(
        &self,
        name: &str,
        on_event: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<(), String> {
        let url = {
            let mut state = lock(&self.state);
            if state.shut_down {
                return Err("MCP servers are shut down".to_owned());
            }
            let entry = state
                .entries
                .iter()
                .find(|e| e.name == name)
                .ok_or_else(|| format!("No MCP server named {name}."))?;
            if entry.status != McpStatus::AuthNeeded {
                return Err(format!("MCP server {name} does not need a login."));
            }
            let Some(McpServerConfig::Http { url, .. }) = &entry.config else {
                return Err(format!(
                    "MCP server {name} is not a Streamable HTTP server."
                ));
            };
            let url = url.clone();
            if state.logins.iter().any(|n| n == name) {
                return Err(format!("A login for {name} is already running."));
            }
            state.logins.push(name.to_owned());
            url
        };
        let hub = self.clone();
        let name = name.to_owned();
        let on_event: Notifier = Arc::new(on_event);
        hoocode_runtime::io_handle().spawn(async move {
            let outcome = hub.run_login(&name, &url, &on_event).await;
            lock(&hub.state).logins.retain(|n| n != &name);
            match outcome {
                Ok(()) => {
                    on_event(format!(
                        "Logged in to {name}. It connects in the background."
                    ));
                    hub.reconnect(&name);
                }
                Err(error) => on_event(format!("Login to {name} failed: {error}")),
            }
        });
        Ok(())
    }

    /// The login itself: begin, show the link, open the browser, wait for the redirect.
    async fn run_login(&self, name: &str, url: &str, on_event: &Notifier) -> Result<(), String> {
        let (authorize_url, handle) = begin_login(url, &self.data_dir)
            .await
            .map_err(|e| e.to_string())?;
        on_event(format!(
            "Log in to {name} in your browser. If it did not open, visit:\n{authorize_url}"
        ));
        oauth::open_browser(&authorize_url);
        handle
            .finish(LOGIN_TIMEOUT)
            .await
            .map_err(|e| e.to_string())
    }

    /// Connects an `AuthNeeded` server again after its login.
    fn reconnect(&self, name: &str) {
        let jobs = {
            let mut state = lock(&self.state);
            if !state.started || state.shut_down {
                return;
            }
            let Some(index) = state
                .entries
                .iter()
                .position(|e| e.name == name && e.status == McpStatus::AuthNeeded)
            else {
                return;
            };
            let entry = &mut state.entries[index];
            let Some(config) = entry.config.clone() else {
                return;
            };
            entry.status = McpStatus::Connecting;
            let job = (index, entry.name.clone(), config);
            self.publish_rows_locked(&state);
            vec![job]
        };
        self.spawn_jobs(jobs);
    }

    /// Start every trusted server in the background. Returns at once.
    pub fn start(&self) {
        let (jobs, notices) = {
            let mut state = lock(&self.state);
            if state.started || state.shut_down {
                return;
            }
            state.started = true;
            let jobs = connecting_jobs(&mut state);
            self.publish_rows_locked(&state);
            (jobs, notices(&state))
        };
        self.tell(notices);
        self.spawn_jobs(jobs);
    }

    /// Source groups that still need a trust decision, in precedence order.
    pub fn pending_prompts(&self) -> Vec<TrustPrompt> {
        lock(&self.state).prompts.clone()
    }

    /// Record a grant for the given trust keys (folder paths or `plugin:<id>`), save the trust
    /// store, and start the servers those sources declare. Returns how many servers started.
    pub fn grant(&self, keys: &[String]) -> Result<usize, String> {
        let grants: Vec<(String, Vec<hoocode_code_mcp::ServerDef>)> = {
            let state = lock(&self.state);
            state
                .prompts
                .iter()
                .filter(|p| keys.contains(&p.key))
                .map(|p| (p.key.clone(), state.config.declared(&p.source).to_vec()))
                .collect()
        };
        if grants.is_empty() {
            return Ok(0);
        }
        TrustStore::update(&self.trust_path, |store| {
            for (key, declared) in &grants {
                store.grant(key, declared);
            }
        })
        .map_err(|e| e.to_string())?;

        let jobs = {
            let mut state = lock(&self.state);
            let granted: Vec<String> = grants.iter().map(|(k, _)| k.clone()).collect();
            state.prompts.retain(|p| !granted.contains(&p.key));
            let mut indices = Vec::new();
            for (index, entry) in state.entries.iter_mut().enumerate() {
                let key = entry.source.trust_key();
                let granted_here = key.is_some_and(|k| granted.contains(&k));
                if granted_here && entry.status == McpStatus::NotTrusted {
                    entry.status = McpStatus::Connecting;
                    indices.push(index);
                }
            }
            self.publish_rows_locked(&state);
            if !state.started || state.shut_down {
                Vec::new()
            } else {
                indices
                    .into_iter()
                    .filter_map(|i| start_job(&state.entries[i], i))
                    .collect()
            }
        };
        let started = jobs.len();
        self.spawn_jobs(jobs);
        Ok(started)
    }

    /// The tool list generation and the tools of every connected server.
    pub fn tool_definitions(&self) -> (u64, Vec<ToolDefinition>) {
        let state = lock(&self.state);
        let tools = state
            .entries
            .iter()
            .flat_map(|e| e.tools.iter().cloned())
            .collect();
        (state.generation, tools)
    }

    /// Every effective server with its state, in precedence order.
    pub fn servers(&self) -> Vec<McpServerInfo> {
        lock(&self.state).entries.iter().map(server_info).collect()
    }

    /// Stops every connected server. Waits at most a few seconds. Safe to call twice.
    pub fn shutdown(&self) {
        self.shutdown_within(SHUTDOWN_WAIT);
    }

    /// [`shutdown`](Self::shutdown) with the wait given by the caller.
    pub fn shutdown_within(&self, timeout: Duration) {
        let Some(wait) = self.begin_shutdown() else {
            return;
        };
        let _ = wait.recv_timeout(timeout);
    }

    /// [`shutdown`](Self::shutdown) without waiting: the servers stop on the io runtime while
    /// the caller goes on. Used where the caller must not block, such as a session that swaps
    /// its hub while a turn is being prepared.
    pub fn shutdown_in_background(&self) {
        // The receiver is dropped: nobody waits for the signal.
        let _ = self.begin_shutdown();
    }

    /// Marks the hub shut down, drops its clients and stops them on the io runtime. The receiver
    /// gets a signal once they have all stopped. `None` when there was nothing to stop.
    fn begin_shutdown(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        let clients: Vec<McpClient> = {
            let mut state = lock(&self.state);
            state.shut_down = true;
            state
                .entries
                .iter_mut()
                .filter_map(|e| e.client.take())
                .collect()
        };
        self.tracker.clear();
        if clients.is_empty() {
            return None;
        }
        let (done, wait) = std::sync::mpsc::channel();
        io_handle().spawn(async move {
            let mut set = tokio::task::JoinSet::new();
            for client in clients {
                set.spawn(async move { client.shutdown().await });
            }
            while set.join_next().await.is_some() {}
            let _ = done.send(());
        });
        Some(wait)
    }

    /// Blocks until no trusted server is still connecting, or `timeout` passes, and returns the
    /// servers still connecting (empty when all finished). Print and rpc call it once, before
    /// their first prompt, from the entry point, never from a runtime worker; the interactive
    /// mode does not wait. A server that connects later is picked up at the next turn.
    pub fn wait_for_startup(&self, timeout: Duration) -> Vec<McpServerInfo> {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.state);
        loop {
            let pending: Vec<McpServerInfo> = if state.started {
                state
                    .entries
                    .iter()
                    .filter(|e| e.status == McpStatus::Connecting)
                    .map(server_info)
                    .collect()
            } else {
                Vec::new()
            };
            let now = Instant::now();
            if pending.is_empty() || state.shut_down || now >= deadline {
                return pending;
            }
            state = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn spawn_jobs(&self, jobs: Vec<(usize, String, McpServerConfig)>) {
        let (elicitation, notifier) = {
            let state = lock(&self.state);
            (state.elicitation.clone(), state.notifier.clone())
        };
        let changed = self.changed.clone();
        let elicitation: Arc<dyn ElicitationHandler> =
            elicitation.unwrap_or_else(|| Arc::new(DeclineAll));
        for (index, name, config) in jobs {
            let state = self.state.clone();
            let data_dir = self.data_dir.clone();
            let elicitation = elicitation.clone();
            let notifier = notifier.clone();
            let changed = changed.clone();
            let tracker = self.tracker.clone();
            let source = CallSource {
                tracker: self.tracker.clone(),
                hub: Arc::downgrade(&self.state),
                index,
            };
            io_handle().spawn(async move {
                let outcome = connect_and_list(&name, config, &data_dir, elicitation).await;
                if lock(&state).shut_down {
                    // The session ended while this server was starting.
                    if let Ok((client, _)) = outcome {
                        client.shutdown().await;
                    }
                    return;
                }
                let mut guard = lock(&state);
                match outcome {
                    Ok((client, tools)) => {
                        let plugin = match &guard.entries[index].source {
                            Source::Plugin { id, .. } => Some(id.clone()),
                            _ => None,
                        };
                        let (definitions, skipped) =
                            definitions(&client, &name, plugin, tools, &source);
                        if let (false, Some(notify)) = (skipped.is_empty(), &notifier) {
                            for message in skipped {
                                notify(message);
                            }
                        }
                        let entry = &mut guard.entries[index];
                        entry.status = McpStatus::Connected;
                        entry.tools = definitions;
                        let changes = client.tool_changes();
                        entry.client = Some(client);
                        guard.generation += 1;
                        publish_server_rows(&tracker, &guard.entries);
                        changed.notify_all();
                        drop(guard);
                        io_handle().spawn(follow_tool_changes(source, name, changes, notifier));
                    }
                    Err(error) => {
                        let secrets = guard.entries[index].secrets.clone();
                        let status = redact_status(status_for(&error), &secrets);
                        let notice = notice_for(&name, &status);
                        guard.entries[index].status = status;
                        // Read now and not at the start: the screen may have come up since.
                        let notifier = guard.notifier.clone();
                        publish_server_rows(&tracker, &guard.entries);
                        changed.notify_all();
                        drop(guard);
                        if let (Some(notice), Some(notify)) = (notice, notifier) {
                            notify(notice);
                        }
                    }
                }
            });
        }
    }
}

/// What the user is told about a server that did not connect.
fn notice_for(name: &str, status: &McpStatus) -> Option<String> {
    match status {
        McpStatus::AuthNeeded => Some(format!(
            "MCP server {name} needs a login. In interactive mode, run /mcp login {name}. Its tools are unavailable."
        )),
        McpStatus::Failed(reason) => Some(format!(
            "MCP server {name} did not start: {reason}. Its tools are unavailable."
        )),
        _ => None,
    }
}

/// The notices of the servers that have failed so far.
fn notices(state: &HubState) -> Vec<String> {
    state
        .entries
        .iter()
        .filter_map(|entry| notice_for(&entry.name, &entry.status))
        .collect()
}

/// The panel's row actions on this hub's rows. `Login` on a server row runs [`McpHub::login`], the
/// code path of `/mcp login <server>`; `Abort` on a call row cancels that call.
impl RowActions for McpHub {
    fn perform(&self, key: &str, action: RowAction, notify: ActionNotifier) -> Result<(), String> {
        match action {
            RowAction::Login => {
                let name = key
                    .strip_prefix(SERVER_KEY_PREFIX)
                    .ok_or_else(|| "Only an MCP server row can log in.".to_owned())?;
                self.login(name, move |message| notify(message))
            }
            RowAction::Abort => {
                let id = key
                    .strip_prefix(CALL_KEY_PREFIX)
                    .and_then(|id| id.parse::<u64>().ok())
                    .ok_or_else(|| "Only an MCP call row can be aborted.".to_owned())?;
                self.tracker.abort(id)
            }
        }
    }
}

/// Publishes the server rows of `entries` (called under the hub's lock, see [`McpHub::set_task_rows`]).
fn publish_server_rows(tracker: &CallTracker, entries: &[Entry]) {
    let servers: Vec<McpServerInfo> = entries.iter().map(server_info).collect();
    tracker.publish_servers(&servers);
}

/// Entries that are trusted and not started yet, as spawn jobs. Marks them `Connecting`.
fn connecting_jobs(state: &mut HubState) -> Vec<(usize, String, McpServerConfig)> {
    state
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.status == McpStatus::Connecting && e.client.is_none())
        .filter_map(|(i, e)| start_job(e, i))
        .collect()
}

/// The spawn job for one entry, if it has a usable config (an entry whose expansion failed
/// has none and never starts).
fn start_job(entry: &Entry, index: usize) -> Option<(usize, String, McpServerConfig)> {
    entry
        .config
        .clone()
        .map(|config| (index, entry.name.clone(), config))
}

async fn connect_and_list(
    name: &str,
    config: McpServerConfig,
    data_dir: &Path,
    elicitation: Arc<dyn ElicitationHandler>,
) -> Result<(McpClient, Vec<McpTool>), McpError> {
    let options = ClientOptions::default();
    // A Streamable HTTP server is reached with its stored OAuth token, when it has one.
    let client = match config {
        McpServerConfig::Http { url, headers } => {
            McpClient::connect_oauth_with_elicitation(
                name,
                url,
                headers,
                data_dir,
                options,
                elicitation,
            )
            .await?
        }
        // Tier C Unix-socket helpers are supervisor-managed and never reach
        // this path, but connecting one directly works the same as stdio:
        // its own Authorization header means OAuth never applies.
        other @ (McpServerConfig::Stdio { .. } | McpServerConfig::Unix { .. }) => {
            McpClient::connect_with_elicitation(name, other, options, elicitation).await?
        }
    };
    match client.list_tools().await {
        Ok(tools) => Ok((client, tools)),
        Err(error) => {
            client.shutdown().await;
            Err(error)
        }
    }
}

fn server_info(entry: &Entry) -> McpServerInfo {
    McpServerInfo {
        name: entry.name.clone(),
        source: entry.source.label(),
        status: entry.status.clone(),
        tool_count: entry.tools.len(),
    }
}

/// Removes the expanded `${VAR}` values from a failure reason. A reason can echo the command or
/// the URL it failed on, and those may carry a token.
fn redact_status(status: McpStatus, secrets: &[String]) -> McpStatus {
    match status {
        McpStatus::Failed(reason) => McpStatus::Failed(redact(reason, secrets)),
        other => other,
    }
}

fn redact(text: String, secrets: &[String]) -> String {
    secrets.iter().fold(text, |text, secret| {
        text.replace(secret.as_str(), "<redacted>")
    })
}

/// The state of a server whose connection failed: `AuthNeeded` when it wants a login (a 401 with
/// no usable token, or a token that could not be refreshed), else `Failed` with the reason.
pub(crate) fn status_for(error: &McpError) -> McpStatus {
    match error {
        McpError::AuthRequired { .. } | McpError::Auth(_) => McpStatus::AuthNeeded,
        other => McpStatus::Failed(other.to_string()),
    }
}

/// Elicitation in print and rpc modes: nobody can answer, so each request is declined and the
/// decline is reported through `report`.
pub struct DeclineElicitation {
    report: Notifier,
}

impl DeclineElicitation {
    pub fn new(report: impl Fn(String) + Send + Sync + 'static) -> Self {
        Self {
            report: Arc::new(report),
        }
    }
}

impl ElicitationHandler for DeclineElicitation {
    fn elicit<'a>(
        &'a self,
        server: &'a str,
        _request: ElicitationRequest,
    ) -> Pin<Box<dyn Future<Output = ElicitationAnswer> + Send + 'a>> {
        Box::pin(async move {
            (self.report)(format!(
                "MCP server {server} asked for input; declined, because this mode cannot ask. Use interactive mode."
            ));
            ElicitationAnswer::Decline
        })
    }
}

fn to_client_config(transport: &Transport) -> McpServerConfig {
    match transport {
        Transport::Stdio {
            command,
            args,
            env,
            cwd,
        } => McpServerConfig::Stdio {
            command: command.clone(),
            args: args.clone(),
            env: env.clone(),
            cwd: cwd.as_deref().map(PathBuf::from),
        },
        Transport::Http { url, headers } => McpServerConfig::Http {
            url: url.clone(),
            headers: headers.clone(),
        },
    }
}

/// The server a tool belongs to, as the tool's calls need it. It does not keep the hub alive.
#[derive(Clone)]
struct CallSource {
    tracker: Arc<CallTracker>,
    hub: Weak<Mutex<HubState>>,
    /// The server's place in the hub's entries.
    index: usize,
}

/// How long a call waits, at its end, for the tool list its own change asks for.
const RELIST_WAIT: Duration = Duration::from_secs(1);

/// Lists a server's tools again each time the server says that they changed, until the
/// connection is gone. The new list applies from the next turn, like a late server's.
async fn follow_tool_changes(
    source: CallSource,
    name: String,
    mut changes: tokio::sync::watch::Receiver<u64>,
    notifier: Option<Notifier>,
) {
    while changes.changed().await.is_ok() {
        let change = *changes.borrow_and_update();
        let client = {
            let Some(hub) = source.hub.upgrade() else {
                return;
            };
            let state = lock(&hub);
            if state.shut_down {
                return;
            }
            state.entries[source.index].client.clone()
        };
        let Some(client) = client else { return };
        let listed = client.list_tools().await;
        let Some(hub) = source.hub.upgrade() else {
            return;
        };
        let mut state = lock(&hub);
        // A list that failed keeps the old tools; the next change asks again.
        if let (Ok(tools), false) = (listed, state.shut_down) {
            let plugin = match &state.entries[source.index].source {
                Source::Plugin { id, .. } => Some(id.clone()),
                _ => None,
            };
            let (tools, skipped) = definitions(&client, &name, plugin, tools, &source);
            if let Some(notify) = &notifier {
                skipped.into_iter().for_each(|message| notify(message));
            }
            state.entries[source.index].tools = tools;
            state.generation += 1;
            publish_server_rows(&source.tracker, &state.entries);
        }
        state.entries[source.index].listed_change = change;
    }
}

impl CallSource {
    /// Waits a moment for the tool list when the call that just ended changed it, so the model
    /// has the new tools in its next turn and not one turn later.
    async fn wait_for_relist(&self, client: &McpClient) {
        let wanted = *client.tool_changes().borrow();
        let listed = || {
            self.hub
                .upgrade()
                .is_none_or(|hub| lock(&hub).entries[self.index].listed_change >= wanted)
        };
        let deadline = Instant::now() + RELIST_WAIT;
        while !listed() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// `text` without the values `${VAR}` expanded to in this server's entry.
    fn redacted(&self, text: String) -> String {
        match self.hub.upgrade() {
            Some(hub) => redact(text, &lock(&hub).entries[self.index].secrets),
            None => text,
        }
    }
}

/// Where a call came from, for its task-panel row.
struct CallSite {
    source: CallSource,
    server: String,
    /// The tool's name on the server (not the `mcp__<server>__<tool>` name the model sees).
    tool: String,
}

/// One [`ToolDefinition`] per listed tool, with its origin (`plugin` owns the server, if a
/// plugin declares it). Calls go to the client on the io runtime. A tool whose name cannot be
/// built is left out, and the second value says so for each one.
fn definitions(
    client: &McpClient,
    server: &str,
    plugin: Option<String>,
    tools: Vec<McpTool>,
    source: &CallSource,
) -> (Vec<ToolDefinition>, Vec<String>) {
    let mut skipped = Vec::new();
    let defs = tools
        .into_iter()
        .filter_map(|tool| {
            let Some(name) = tool_name(server, &tool.name) else {
                skipped.push(format!(
                    "mcp {server} tool {:?} not loaded: its name has no usable characters",
                    tool.name
                ));
                return None;
            };
            let origin = ToolOrigin::Mcp {
                server: server.to_owned(),
                tool: tool.name.clone(),
                plugin: plugin.clone(),
            };
            let remote = tool.name.clone();
            let client = client.clone();
            let handle = io_handle();
            let site = CallSite {
                source: source.clone(),
                server: server.to_owned(),
                tool: remote.clone(),
            };
            Some(ToolDefinition {
                origin,
                // MCP tools have no renderer hint in v1 (plugins.md).
                render: None,
                label: name.clone(),
                name,
                description: tool.description.clone().unwrap_or_default(),
                prompt_snippet: None,
                prompt_guidelines: Vec::new(),
                parameters: tool.input_schema,
                prepare_arguments: None,
                execution_mode: None,
                background: false,
                background_when: None,
                background_placeholder: None,
                ordered_start: false,
                abort_grace: None,
                preflight: None,
                execute: Arc::new(move |_id, params, signal, on_update, _ctx| {
                    call_blocking(&handle, &client, &remote, params, signal, on_update, &site)
                }),
            })
        })
        .collect();
    (defs, skipped)
}

/// Runs one `tools/call` from a tool's blocking thread. The turn's abort signal cancels the
/// call; progress reports go to `on_update` as text. The call's task-panel row (and the
/// `Abort` action on it) follow the call: see [`CallTracker`].
fn call_blocking(
    handle: &Handle,
    client: &McpClient,
    remote: &str,
    params: serde_json::Value,
    signal: Option<AbortSignal>,
    on_update: Option<AgentToolUpdateCallback>,
    site: &CallSite,
) -> Result<AgentToolResult, ToolError> {
    let cancel = CancellationToken::new();
    let _row = CallTracker::start(
        &site.source.tracker,
        &site.server,
        &site.tool,
        cancel.clone(),
        handle,
    );
    let (progress_tx, mut progress_rx) = tokio::sync::watch::channel(None::<ToolProgress>);
    let options = CallOptions {
        cancel: cancel.clone(),
        progress: Some(progress_tx),
    };
    let outcome = handle.block_on(async {
        let mut call = std::pin::pin!(client.call_tool(remote, params, options));
        let mut progress_open = true;
        let mut aborting = false;
        loop {
            tokio::select! {
                biased;
                result = &mut call => break result,
                _ = wait_for_abort(signal.as_ref()), if !aborting => {
                    aborting = true;
                    cancel.cancel();
                }
                changed = progress_rx.changed(), if progress_open => match changed {
                    Ok(()) => {
                        let latest = progress_rx.borrow_and_update().clone();
                        if let (Some(progress), Some(update)) = (latest, on_update.as_ref()) {
                            update(progress_result(&progress));
                        }
                    }
                    Err(_) => progress_open = false,
                },
            }
        }
    });
    handle.block_on(site.source.wait_for_relist(client));
    match outcome {
        Err(error) => Err(site.source.redacted(error.to_string()).into()),
        Ok(output) => output_result(output),
    }
}

async fn wait_for_abort(signal: Option<&AbortSignal>) {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => std::future::pending().await,
    }
}

fn progress_result(progress: &ToolProgress) -> AgentToolResult {
    let mut text = match progress.total {
        Some(total) => format!("{}/{}", progress.progress, total),
        None => progress.progress.to_string(),
    };
    if let Some(message) = &progress.message {
        text.push(' ');
        text.push_str(message);
    }
    AgentToolResult {
        content: vec![Content::text(text)],
        details: serde_json::Value::Null,
        terminate: false,
    }
}

fn output_result(output: ToolOutput) -> Result<AgentToolResult, ToolError> {
    let mut content: Vec<Content> = output
        .content
        .into_iter()
        .map(|block| match block {
            ToolContent::Text(text) => Content::text(text),
            ToolContent::Image { mime_type, data } => Content::Image(ImageContent {
                data,
                media_type: mime_type,
            }),
        })
        .collect();
    if output.is_error {
        let text: String = content
            .iter()
            .filter_map(|c| match c {
                Content::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = if text.is_empty() {
            "the MCP tool reported an error".to_owned()
        } else {
            text
        };
        return Err(text.into());
    }
    if content.is_empty() {
        content.push(Content::text("(no output)"));
    }
    Ok(AgentToolResult {
        content,
        details: serde_json::Value::Null,
        terminate: false,
    })
}

/// The question the trust prompt asks for one source, and under it which servers, or what
/// changed.
pub fn trust_question(prompt: &TrustPrompt, servers: &[McpServerInfo]) -> String {
    let names: Vec<&str> = servers
        .iter()
        .filter(|s| s.source == prompt.source.label())
        .map(|s| s.name.as_str())
        .collect();
    let listed = if names.is_empty() {
        String::new()
    } else {
        format!(": {}", names.join(", "))
    };
    match &prompt.status {
        TrustStatus::Changed(diff) => {
            let mut parts = Vec::new();
            if !diff.added.is_empty() {
                parts.push(format!("added {}", diff.added.join(", ")));
            }
            if !diff.changed.is_empty() {
                parts.push(format!("changed {}", diff.changed.join(", ")));
            }
            if !diff.removed.is_empty() {
                parts.push(format!("removed {}", diff.removed.join(", ")));
            }
            format!(
                "Trust the changed MCP servers from {}?\nSince you trusted them: {}.",
                prompt.source.label(),
                parts.join("; ")
            )
        }
        _ => format!(
            "Trust MCP servers from {}?\n{}{listed}. They run on this computer with your access, so trust only ones you know. The others do not start.",
            prompt.source.label(),
            prompt.source.path().display(),
        ),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_error_maps_to_auth_needed_and_others_to_failed() {
        let auth = McpError::AuthRequired {
            server: "docs".to_owned(),
            www_authenticate: "Bearer".to_owned(),
        };
        assert_eq!(status_for(&auth), McpStatus::AuthNeeded);
        assert_eq!(
            status_for(&McpError::Auth("refresh rejected".to_owned())),
            McpStatus::AuthNeeded
        );
        // A 401 to the entry's own Authorization header is a failure a login cannot fix.
        let own = McpError::Unauthorized("check the Authorization header".to_owned());
        assert_eq!(
            status_for(&own),
            McpStatus::Failed("unauthorized: check the Authorization header".to_owned())
        );
        // The message text no longer decides: a connect failure that says "401" is just failed.
        let other = McpError::Connect("server said 401 unauthorized in its banner".to_owned());
        assert!(matches!(status_for(&other), McpStatus::Failed(_)));
    }
}
