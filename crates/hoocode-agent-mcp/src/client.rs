//! One MCP server connection: caps, deadlines, cancellation, progress and a
//! single reconnect after a drop.
//!
//! Every wait has a deadline: the permit wait, connecting, sending and the
//! response. A call that times out or is cancelled sends `notifications/cancelled`
//! to the server, so the server can stop the work (`docs/design/concurrency.md`
//! section 4).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{HeaderName, HeaderValue};
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CancelledNotificationParam, ClientConfig,
    ClientNotification, ClientRequest, CustomNotification, ElicitRequestParams, ElicitResult,
    ElicitationAction, ElicitationCapability, FormElicitationCapability, ListToolsResult,
    PaginatedRequestParams, ProgressNotificationParam, ProgressToken, RequestId, RequestMetaObject,
    ServerResult, UrlElicitationCapability,
};
use rmcp::service::{
    ClientInitializeError, NotificationContext, Peer, PeerRequestOptions, RequestContext,
    RunningService, ServiceError,
};
use rmcp::transport::auth::AuthClient;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpError,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{ClientHandler, ErrorData, RoleClient, ServiceExt};
use serde_json::Value;
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::config::McpServerConfig;
use crate::elicitation::{DeclineAll, ElicitationAnswer, ElicitationHandler, ElicitationRequest};
use crate::error::McpError;
use crate::oauth;
use crate::result::{from_call_result, ToolOutput};
use crate::stdio::{self, StderrTail};

/// Most requests in flight to one server; the rest wait for a permit.
pub const MAX_IN_FLIGHT_REQUESTS: usize = 8;
/// Largest response accepted from a server. A bigger tool result becomes an
/// error result; a bigger tool list is an error.
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// Default deadline for one request, from the start of the wait for a permit.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Largest server-sent event accepted on a Streamable HTTP connection, in bytes
/// (`docs/design/concurrency.md` section 3). A bigger event fails the request.
pub const MAX_SSE_EVENT_BYTES: usize = 16 * 1024 * 1024;
/// Request URI used for Unix-socket connections. The host is irrelevant: the
/// connection goes through the socket, and hyper sets the `Host` header.
const UNIX_SOCKET_URI: &str = "http://localhost/mcp";
/// `_meta` key carrying the tier C agent identity on every `tools/call`
/// (`docs/design/plugins.md`).
pub const AGENT_META_KEY: &str = "dev.hoocode/agent";
/// Most pages of a tool list read before giving up.
const MAX_LIST_PAGES: usize = 1000;
/// How long a cancel notification may take to send.
const CANCEL_NOTIFY_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a shutdown may take before the child process is killed.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Limits for one client. The defaults are the caps in `docs/design/concurrency.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientOptions {
    /// Deadline for one request, including the wait for a permit and connecting.
    pub request_timeout: Duration,
    /// Deadline for starting the server and initializing the session. `None`
    /// uses `request_timeout`.
    pub connect_timeout: Option<Duration>,
    /// Requests in flight at once (at least 1).
    pub max_in_flight: usize,
    /// Largest response accepted, in bytes.
    pub max_response_bytes: usize,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            connect_timeout: None,
            max_in_flight: MAX_IN_FLIGHT_REQUESTS,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

/// A progress report from a running tool, as the server sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolProgress {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

/// Options for one `tools/call`.
#[derive(Debug)]
pub struct CallOptions {
    /// Cancelling it aborts the call: the client returns [`McpError::Cancelled`]
    /// and tells the server.
    pub cancel: CancellationToken,
    /// Receives the latest progress report. Only the newest value is kept; older
    /// ones are overwritten. The channel closes when the call ends. A report
    /// that arrives before the request is sent to the server's route is not
    /// delivered; that window is a few microseconds, and progress is best effort.
    pub progress: Option<watch::Sender<Option<ToolProgress>>>,
}

impl Default for CallOptions {
    fn default() -> Self {
        Self {
            cancel: CancellationToken::new(),
            progress: None,
        }
    }
}

/// A tool as the server lists it. The name is the server's own name; use
/// [`crate::tool_name`] for the model-facing name.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

/// Client handler: routes progress to the calls that wait for it and records
/// tool-list changes.
#[derive(Clone)]
struct Handler {
    progress: Arc<ProgressRoutes>,
    tools_changed: Arc<AtomicBool>,
    /// How many times the server said so, for [`McpClient::tool_changes`].
    changes: Arc<watch::Sender<u64>>,
    /// The last words of the newest server process (stdio only).
    said: Arc<Mutex<StderrTail>>,
    /// Answers the server's `elicitation/create` requests, with the server's name.
    elicitation: Elicitation,
}

#[derive(Clone)]
struct Elicitation {
    server: Arc<str>,
    handler: Arc<dyn ElicitationHandler>,
}

impl Handler {
    fn new(server: &str, elicitation: Arc<dyn ElicitationHandler>) -> Self {
        Self {
            progress: Arc::default(),
            tools_changed: Arc::default(),
            changes: Arc::new(watch::channel(0).0),
            said: Arc::default(),
            elicitation: Elicitation {
                server: Arc::from(server),
                handler: elicitation,
            },
        }
    }
}

impl ClientHandler for Handler {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.progress.deliver(params);
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.tools_changed.store(true, Ordering::SeqCst);
        self.changes.send_modify(|count| *count += 1);
    }

    /// Declares form and URL elicitation, so servers may ask.
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.capabilities.elicitation = Some(
            ElicitationCapability::new()
                .with_form(FormElicitationCapability::default())
                .with_url(UrlElicitationCapability::default()),
        );
        info
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let question = match request {
            ElicitRequestParams::FormElicitationParams {
                message,
                requested_schema,
                ..
            } => ElicitationRequest::Form {
                message,
                schema: serde_json::to_value(&requested_schema).unwrap_or(Value::Null),
            },
            ElicitRequestParams::UrlElicitationParams {
                message,
                url,
                elicitation_id,
                ..
            } => ElicitationRequest::Url {
                message,
                url,
                elicitation_id,
            },
            // A mode this client does not know: decline.
            _ => return Ok(ElicitResult::new(ElicitationAction::Decline)),
        };
        let answer = self
            .elicitation
            .handler
            .elicit(&self.elicitation.server, question)
            .await;
        Ok(match answer {
            ElicitationAnswer::Accept(content) => {
                let mut result = ElicitResult::new(ElicitationAction::Accept);
                result.content = content;
                result
            }
            ElicitationAnswer::Decline => ElicitResult::new(ElicitationAction::Decline),
            ElicitationAnswer::Cancel => ElicitResult::new(ElicitationAction::Cancel),
        })
    }
}

/// Progress senders of the calls in flight, by progress token.
#[derive(Default)]
struct ProgressRoutes {
    routes: Mutex<HashMap<ProgressToken, watch::Sender<Option<ToolProgress>>>>,
}

impl ProgressRoutes {
    fn deliver(&self, params: ProgressNotificationParam) {
        let routes = lock(&self.routes);
        if let Some(sender) = routes.get(&params.progress_token) {
            sender.send_replace(Some(ToolProgress {
                progress: params.progress,
                total: params.total,
                message: params.message,
            }));
        }
    }
}

/// Removes a progress route when its call ends.
struct RouteGuard {
    routes: Arc<ProgressRoutes>,
    token: ProgressToken,
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        lock(&self.routes.routes).remove(&self.token);
    }
}

/// The live connection, tagged so that only the request that found it dead
/// can replace it.
struct Session {
    service: RunningService<RoleClient, Handler>,
    generation: u64,
}

struct Inner {
    server: String,
    config: McpServerConfig,
    /// Set for OAuth connections: the hoocode data directory holding tokens.
    oauth_dir: Option<PathBuf>,
    /// The entry carries its own `Authorization` header: it is the only credential, so OAuth
    /// is never used and a 401 is [`McpError::Unauthorized`].
    own_auth: bool,
    options: ClientOptions,
    permits: Arc<Semaphore>,
    handler: Handler,
    session: tokio::sync::Mutex<Option<Session>>,
    next_generation: AtomicU64,
    /// `_meta` entries merged into every `tools/call` (tier C agent identity).
    call_meta: Mutex<Option<serde_json::Map<String, Value>>>,
    /// Set by `shutdown`: calls fail instead of starting the server again.
    closed: AtomicBool,
}

/// A connection to one MCP server. Clones share the connection.
#[derive(Clone)]
pub struct McpClient {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("server", &self.inner.server)
            .finish_non_exhaustive()
    }
}

impl McpClient {
    /// Starts the server and initializes the session, within
    /// `options.connect_timeout` (else `options.request_timeout`). `server` is the name used in
    /// tool names.
    ///
    /// A Streamable HTTP server that answers 401 with no stored token gives
    /// [`McpError::AuthRequired`]; see [`connect_oauth`](Self::connect_oauth).
    pub async fn connect(
        server: impl Into<String>,
        config: McpServerConfig,
        options: ClientOptions,
    ) -> Result<Self, McpError> {
        Self::connect_with(server.into(), config, None, options, Arc::new(DeclineAll)).await
    }

    /// [`connect`](Self::connect) with a handler for the server's elicitation requests. The
    /// handler is kept for reconnects.
    pub async fn connect_with_elicitation(
        server: impl Into<String>,
        config: McpServerConfig,
        options: ClientOptions,
        elicitation: Arc<dyn ElicitationHandler>,
    ) -> Result<Self, McpError> {
        Self::connect_with(server.into(), config, None, options, elicitation).await
    }

    /// Connects to a Streamable HTTP server that uses OAuth, with tokens kept
    /// under `data_dir` (see [`oauth::token_store_dir`]).
    ///
    /// When `headers` has an `Authorization` header (any letter case), OAuth is not used at
    /// all: the stored tokens are not read, and a 401 is [`McpError::Unauthorized`].
    ///
    /// A stored token for the server's authorization server is used, and
    /// refreshed when it is near expiry or rejected. With no usable token the
    /// server's 401 gives [`McpError::AuthRequired`]: run
    /// [`oauth::begin_login`], finish the login, then connect again.
    pub async fn connect_oauth(
        server: impl Into<String>,
        url: impl Into<String>,
        headers: BTreeMap<String, String>,
        data_dir: &Path,
        options: ClientOptions,
    ) -> Result<Self, McpError> {
        let config = McpServerConfig::Http {
            url: url.into(),
            headers,
        };
        Self::connect_with(
            server.into(),
            config,
            Some(data_dir.to_path_buf()),
            options,
            Arc::new(DeclineAll),
        )
        .await
    }

    /// [`connect_oauth`](Self::connect_oauth) with a handler for elicitation requests.
    pub async fn connect_oauth_with_elicitation(
        server: impl Into<String>,
        url: impl Into<String>,
        headers: BTreeMap<String, String>,
        data_dir: &Path,
        options: ClientOptions,
        elicitation: Arc<dyn ElicitationHandler>,
    ) -> Result<Self, McpError> {
        let config = McpServerConfig::Http {
            url: url.into(),
            headers,
        };
        Self::connect_with(
            server.into(),
            config,
            Some(data_dir.to_path_buf()),
            options,
            elicitation,
        )
        .await
    }

    async fn connect_with(
        server: String,
        config: McpServerConfig,
        oauth_dir: Option<PathBuf>,
        options: ClientOptions,
        elicitation: Arc<dyn ElicitationHandler>,
    ) -> Result<Self, McpError> {
        let options = ClientOptions {
            max_in_flight: options.max_in_flight.max(1),
            ..options
        };
        // A server with its own Authorization header connects without OAuth and never reads
        // the stored tokens (docs/design/mcp.md).
        let own_auth = has_own_authorization(&config);
        let oauth_dir = if own_auth { None } else { oauth_dir };
        let handler = Handler::new(&server, elicitation);
        let connect_timeout = options.connect_timeout.unwrap_or(options.request_timeout);
        let started = bounded_by(connect_timeout, async {
            start(
                &server,
                &config,
                handler.clone(),
                oauth_dir.as_deref(),
                own_auth,
            )
            .await
        })
        .await;
        let service = match started {
            Ok(service) => service,
            // A server that hangs while it starts (it waits for a login, say) may have said why.
            Err(McpError::Timeout(after)) => {
                let tail = lock(&handler.said).clone();
                let said = tail.last_words().await;
                return Err(match said {
                    Some(said) => McpError::Connect(format!(
                        "the server did not answer within {}s. It said: {}",
                        after.as_secs_f64(),
                        without_values(said, &config)
                    )),
                    None => McpError::Timeout(after),
                });
            }
            Err(error) => return Err(error),
        };
        let inner = Inner {
            server,
            config,
            oauth_dir,
            own_auth,
            permits: Arc::new(Semaphore::new(options.max_in_flight)),
            options,
            handler,
            session: tokio::sync::Mutex::new(Some(Session {
                service,
                generation: 0,
            })),
            next_generation: AtomicU64::new(1),
            call_meta: Mutex::new(None),
            closed: AtomicBool::new(false),
        };
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// The server name given to [`connect`](Self::connect).
    pub fn server_name(&self) -> &str {
        &self.inner.server
    }

    /// True once the server has sent `notifications/tools/list_changed`, until
    /// [`take_tools_changed`](Self::take_tools_changed) clears it.
    pub fn tools_changed(&self) -> bool {
        self.inner.handler.tools_changed.load(Ordering::SeqCst)
    }

    /// Returns the tool-list-changed flag and clears it.
    pub fn take_tools_changed(&self) -> bool {
        self.inner
            .handler
            .tools_changed
            .swap(false, Ordering::SeqCst)
    }

    /// Counts the server's `notifications/tools/list_changed`. The channel closes once the
    /// connection is gone, and holding the receiver does not keep the connection open.
    pub fn tool_changes(&self) -> watch::Receiver<u64> {
        self.inner.handler.changes.subscribe()
    }

    /// Lists every tool, reading all pages. Deadline and in-flight cap apply to each page.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, McpError> {
        let cancel = CancellationToken::new();
        let deadline = self.deadline();
        let mut tools = Vec::new();
        let mut bytes = 0usize;
        let mut cursor = None;
        for _ in 0..MAX_LIST_PAGES {
            let page = self.list_page(&cancel, deadline, cursor.take()).await?;
            bytes += serde_json::to_vec(&page.tools)
                .map_err(|e| McpError::Protocol(e.to_string()))?
                .len();
            if bytes > self.inner.options.max_response_bytes {
                return Err(McpError::TooLarge {
                    limit: self.inner.options.max_response_bytes,
                });
            }
            tools.extend(page.tools.into_iter().map(|tool| McpTool {
                name: tool.name.to_string(),
                description: tool.description.map(|d| d.to_string()),
                input_schema: Value::Object((*tool.input_schema).clone()),
            }));
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => return Ok(tools),
            }
        }
        Err(McpError::Protocol(format!(
            "the server listed more than {MAX_LIST_PAGES} pages of tools"
        )))
    }

    /// Sets the `_meta` entries merged into every `tools/call` this client
    /// sends (tier C agent identity under [`AGENT_META_KEY`]). Replaces any
    /// previous value.
    pub fn set_call_meta(&self, meta: serde_json::Map<String, Value>) {
        *lock(&self.inner.call_meta) = Some(meta);
    }

    /// Sends a custom client->server notification (tier C lifecycle events
    /// such as `hoocode/agentStarted`). Fire-and-forget: the server never
    /// answers.
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let cancel = CancellationToken::new();
        let deadline = self.deadline();
        let (peer, _generation) = self.bounded(&cancel, deadline, self.live_peer()).await?;
        let notification = ClientNotification::CustomNotification(CustomNotification::new(
            method.to_owned(),
            Some(params),
        ));
        self.bounded(&cancel, deadline, async {
            peer.send_notification(notification)
                .await
                .map_err(|e| map_service(&self.inner.server, e, self.inner.own_auth))
        })
        .await
    }

    /// Calls `tool` (the server's own name) with `arguments`, which must be a
    /// JSON object or null.
    ///
    /// A tool that fails and says so comes back as `Ok` with `is_error` set.
    /// `Err` means the request itself failed: deadline, cancel, dropped server.
    /// A response over the size cap comes back as an error result.
    pub async fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        options: CallOptions,
    ) -> Result<ToolOutput, McpError> {
        let arguments = match arguments {
            Value::Object(map) => Some(map),
            Value::Null => None,
            _ => {
                return Err(McpError::Config(
                    "tool arguments must be a JSON object".to_owned(),
                ))
            }
        };
        let CallOptions { cancel, progress } = options;
        let deadline = self.deadline();
        let _permit = self.acquire_permit(&cancel, deadline).await?;
        // `_meta` configured on the client (tier C agent identity) rides on
        // the request envelope; rmcp serializes it into `params._meta`.
        let configured_meta = lock(&self.inner.call_meta).clone().map(|map| {
            let mut meta = RequestMetaObject::new();
            for (key, value) in map {
                meta.insert(key, value);
            }
            meta
        });

        let mut params = CallToolRequestParams::new(tool.to_owned());
        params.arguments = arguments;
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));

        // The request is re-sent at most once, and only if it never left the
        // client: the server cannot have run it.
        let mut progress = progress;
        let mut retried = false;
        loop {
            let (peer, generation) = self.bounded(&cancel, deadline, self.live_peer()).await?;
            let request_options = configured_meta
                .clone()
                .map_or_else(PeerRequestOptions::no_options, |meta| {
                    PeerRequestOptions::no_options().with_meta(meta)
                });
            let sent = self
                .bounded(&cancel, deadline, async {
                    Ok(peer
                        .send_cancellable_request(request.clone(), request_options)
                        .await)
                })
                .await?;
            let handle = match sent {
                Ok(handle) => handle,
                Err(ServiceError::TransportClosed) if !retried => {
                    retried = true;
                    self.reset_session(generation).await;
                    continue;
                }
                Err(error) => {
                    if matches!(error, ServiceError::TransportClosed) {
                        self.reset_session(generation).await;
                    }
                    return Err(map_service(&self.inner.server, error, self.inner.own_auth));
                }
            };

            // Progress from the server reaches the sender through this route. The
            // route is removed when the call ends.
            let _route = progress.take().map(|sender| {
                let token = handle.progress_token.clone();
                lock(&self.inner.handler.progress.routes).insert(token.clone(), sender);
                RouteGuard {
                    routes: Arc::clone(&self.inner.handler.progress),
                    token,
                }
            });

            let id = handle.id.clone();
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                r = tokio::time::timeout_at(deadline, handle.await_response()) => Some(r),
            };
            let result = match response {
                None => {
                    notify_cancelled(&peer, id, "cancelled by the client").await;
                    return Err(McpError::Cancelled);
                }
                Some(Err(_elapsed)) => {
                    notify_cancelled(&peer, id, "request timeout").await;
                    return Err(McpError::Timeout(self.inner.options.request_timeout));
                }
                Some(Ok(Err(error))) => {
                    if matches!(error, ServiceError::TransportClosed) {
                        self.reset_session(generation).await;
                    }
                    return Err(map_service(&self.inner.server, error, self.inner.own_auth));
                }
                Some(Ok(Ok(result))) => result,
            };
            return match result {
                ServerResult::CallToolResult(result) => {
                    let output = from_call_result(result);
                    if output.payload_bytes() > self.inner.options.max_response_bytes {
                        Ok(ToolOutput::error_text(format!(
                            "MCP response exceeds {} bytes",
                            self.inner.options.max_response_bytes
                        )))
                    } else {
                        Ok(output)
                    }
                }
                ServerResult::InputRequiredResult(_) => Err(McpError::Protocol(
                    "the server asked for input during a tool call; this client does not support that"
                        .to_owned(),
                )),
                _ => Err(McpError::Protocol(
                    "unexpected response to tools/call".to_owned(),
                )),
            };
        }
    }

    /// Closes the session and stops the server process (stdio) or drops the
    /// HTTP session. Waits at most a few seconds. Later calls fail with
    /// [`McpError::Disconnected`]; they do not start the server again.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let taken = self.inner.session.lock().await.take();
        if let Some(session) = taken {
            let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, session.service.cancel()).await;
        }
    }

    fn deadline(&self) -> Instant {
        Instant::now() + self.inner.options.request_timeout
    }

    /// Runs `fut` until `deadline`, or until `cancel` fires.
    async fn bounded<T>(
        &self,
        cancel: &CancellationToken,
        deadline: Instant,
        fut: impl Future<Output = Result<T, McpError>>,
    ) -> Result<T, McpError> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(McpError::Cancelled),
            r = tokio::time::timeout_at(deadline, fut) => match r {
                Ok(result) => result,
                Err(_elapsed) => Err(McpError::Timeout(self.inner.options.request_timeout)),
            },
        }
    }

    async fn acquire_permit(
        &self,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<OwnedSemaphorePermit, McpError> {
        let permits = Arc::clone(&self.inner.permits);
        self.bounded(cancel, deadline, async move {
            permits
                .acquire_owned()
                .await
                .map_err(|_| McpError::Protocol("the request limiter closed".to_owned()))
        })
        .await
    }

    async fn list_page(
        &self,
        cancel: &CancellationToken,
        deadline: Instant,
        cursor: Option<String>,
    ) -> Result<ListToolsResult, McpError> {
        let _permit = self.acquire_permit(cancel, deadline).await?;
        let mut params = PaginatedRequestParams::default();
        params.cursor = cursor;
        let mut retried = false;
        loop {
            let (peer, generation) = self.bounded(cancel, deadline, self.live_peer()).await?;
            let result = self
                .bounded(cancel, deadline, {
                    let params = params.clone();
                    let server = self.inner.server.as_str();
                    let own_auth = self.inner.own_auth;
                    async move {
                        peer.list_tools(Some(params))
                            .await
                            .map_err(|e| map_service(server, e, own_auth))
                    }
                })
                .await;
            match result {
                Ok(page) => return Ok(page),
                // Listing is safe to repeat: reconnect and try once more.
                Err(McpError::Disconnected(_)) if !retried => {
                    retried = true;
                    self.reset_session(generation).await;
                }
                Err(error) => {
                    if matches!(error, McpError::Disconnected(_)) {
                        self.reset_session(generation).await;
                    }
                    return Err(error);
                }
            }
        }
    }

    /// The live session's peer. If the server dropped, starts it again once.
    async fn live_peer(&self) -> Result<(Peer<RoleClient>, u64), McpError> {
        let mut slot = self.inner.session.lock().await;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(McpError::Disconnected(
                "the client was shut down".to_owned(),
            ));
        }
        if let Some(session) = slot.as_ref() {
            if !session.service.is_closed() {
                return Ok((session.service.peer().clone(), session.generation));
            }
        }
        // Dropping the old session stops its process.
        *slot = None;
        let service = start(
            &self.inner.server,
            &self.inner.config,
            self.inner.handler.clone(),
            self.inner.oauth_dir.as_deref(),
            self.inner.own_auth,
        )
        .await?;
        let generation = self.inner.next_generation.fetch_add(1, Ordering::SeqCst);
        let peer = service.peer().clone();
        *slot = Some(Session {
            service,
            generation,
        });
        Ok((peer, generation))
    }

    /// Drops the session if it is still the one that failed.
    async fn reset_session(&self, generation: u64) {
        let Ok(mut slot) = tokio::time::timeout(
            self.inner.options.request_timeout,
            self.inner.session.lock(),
        )
        .await
        else {
            return;
        };
        if slot
            .as_ref()
            .is_some_and(|session| session.generation == generation)
        {
            *slot = None;
        }
    }
}

/// Starts the server for `config` and initializes the MCP session. With
/// `oauth_dir`, a Streamable HTTP server is reached with its stored OAuth token. `own_auth`
/// says the entry has its own `Authorization` header (then `oauth_dir` is `None`).
async fn start(
    server: &str,
    config: &McpServerConfig,
    handler: Handler,
    oauth_dir: Option<&Path>,
    own_auth: bool,
) -> Result<RunningService<RoleClient, Handler>, McpError> {
    match config {
        McpServerConfig::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let said = StderrTail::default();
            *lock(&handler.said) = said.clone();
            let transport = stdio::spawn(command, args, env, cwd.as_deref(), &said)
                .map_err(|e| McpError::Connect(cannot_start(command, &e)))?;
            let error = match handler.serve(transport).await {
                Ok(service) => return Ok(service),
                // Its stdout closed, or its stdin did before the first message was written.
                Err(
                    ClientInitializeError::ConnectionClosed(_)
                    | ClientInitializeError::TransportError { .. },
                ) => "the server stopped while it was starting".to_owned(),
                Err(error) => error.to_string(),
            };
            Err(McpError::Connect(match said.last_words().await {
                Some(said) => format!("{error}. It said: {}", without_values(said, config)),
                None => error,
            }))
        }
        McpServerConfig::Http { url, headers } => {
            let custom = custom_headers(headers)?;
            let mut config =
                StreamableHttpClientTransportConfig::with_uri(url.as_str()).custom_headers(custom);
            config.max_sse_event_size = MAX_SSE_EVENT_BYTES;
            let result = match oauth_dir {
                None => {
                    handler
                        .serve(StreamableHttpClientTransport::from_config(config))
                        .await
                }
                Some(dir) => {
                    let manager = oauth::authorization_manager(url, dir).await?;
                    let client = AuthClient::new(reqwest::Client::new(), manager);
                    handler
                        .serve(StreamableHttpClientTransport::with_client(client, config))
                        .await
                }
            };
            result.map_err(|e| {
                http_error(url, &e).unwrap_or_else(|| connect_error(server, e, own_auth))
            })
        }
        McpServerConfig::Unix { path, headers } => {
            start_unix(server, path, headers, handler, own_auth).await
        }
    }
}

/// Why a command did not start, in plain words.
fn cannot_start(command: &str, error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            format!("cannot start {command}: no such command (or its cwd does not exist)")
        }
        std::io::ErrorKind::PermissionDenied => {
            format!("cannot start {command}: permission denied")
        }
        _ => format!("cannot start {command}: {error}"),
    }
}

/// `text` without the values the entry gives the server: a server may print its own token.
/// Short values and paths stay, since they say what went wrong and hide nothing.
fn without_values(text: String, config: &McpServerConfig) -> String {
    let McpServerConfig::Stdio { env, .. } = config else {
        return text;
    };
    env.values()
        .filter(|value| value.len() >= 8 && !value.starts_with('/'))
        .fold(text, |text, value| {
            text.replace(value.as_str(), "<redacted>")
        })
}

/// A failed connection to a Streamable HTTP server in plain words, for the failures a user can
/// put right: nobody listens, the name does not exist, or another page answers.
fn http_error(url: &str, error: &ClientInitializeError) -> Option<McpError> {
    let ClientInitializeError::TransportError { error, .. } = error else {
        return None;
    };
    // The query may hold a key.
    let shown = url.split(['?', '#']).next().unwrap_or(url);
    let reason = match error
        .error
        .downcast_ref::<StreamableHttpError<reqwest::Error>>()?
    {
        StreamableHttpError::Client(error) => {
            format!("cannot reach {shown}: {}", root_cause(error))
        }
        StreamableHttpError::UnexpectedServerResponse(text) if !text.starts_with("HTTP 401") => {
            let text: String = text.chars().take(200).collect();
            format!("{shown} is not an MCP server: it answered {text}")
        }
        StreamableHttpError::UnexpectedContentType(kind) => format!(
            "{shown} is not an MCP server: it answered with {}",
            kind.as_deref().unwrap_or("no content type")
        ),
        _ => return None,
    };
    Some(McpError::Connect(reason))
}

/// The innermost cause, which names what failed ("Connection refused").
fn root_cause(error: &dyn std::error::Error) -> String {
    let mut cause = error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    let cause = cause.to_string();
    match cause.rfind(" (os error ") {
        Some(at) => cause[..at].to_owned(),
        None => cause,
    }
}

/// Converts configured headers to rmcp's map. Never logs the values: one of
/// them may be the bearer token.
fn custom_headers(
    headers: &BTreeMap<String, String>,
) -> Result<HashMap<HeaderName, HeaderValue>, McpError> {
    headers
        .iter()
        .map(|(name, value)| {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| McpError::Config(format!("header name {name:?}: {e}")))?;
            let value = HeaderValue::from_str(value)
                .map_err(|e| McpError::Config(format!("value of header {name}: {e}")))?;
            Ok((name, value))
        })
        .collect()
}

/// Starts a Streamable HTTP session through a Unix socket. The host of the
/// URI is irrelevant (the connection goes through the socket) and OAuth never
/// applies. Needs `#[cfg(unix)]`: reqwest only has `unix_socket` there.
#[cfg(unix)]
async fn start_unix(
    server: &str,
    path: &Path,
    headers: &BTreeMap<String, String>,
    handler: Handler,
    own_auth: bool,
) -> Result<RunningService<RoleClient, Handler>, McpError> {
    let custom = custom_headers(headers)?;
    let client = reqwest::Client::builder()
        .unix_socket(path)
        .build()
        .map_err(|e| McpError::Config(format!("cannot use Unix socket {}: {e}", path.display())))?;
    let mut config =
        StreamableHttpClientTransportConfig::with_uri(UNIX_SOCKET_URI).custom_headers(custom);
    config.max_sse_event_size = MAX_SSE_EVENT_BYTES;
    handler
        .serve(StreamableHttpClientTransport::with_client(client, config))
        .await
        .map_err(|e| connect_error(server, e, own_auth))
}

/// Unix sockets need a Unix platform: a clear error everywhere else.
#[cfg(not(unix))]
async fn start_unix(
    _server: &str,
    _path: &Path,
    _headers: &BTreeMap<String, String>,
    _handler: Handler,
    _own_auth: bool,
) -> Result<RunningService<RoleClient, Handler>, McpError> {
    Err(McpError::Config(
        "Unix-socket MCP servers are not supported on this platform".to_owned(),
    ))
}

/// True when a Streamable HTTP entry sends its own `Authorization` header (any letter case).
fn has_own_authorization(config: &McpServerConfig) -> bool {
    matches!(
        config,
        McpServerConfig::Http { headers, .. } | McpServerConfig::Unix { headers, .. }
            if headers.keys().any(|name| name.eq_ignore_ascii_case("authorization"))
    )
}

/// The 401 of a request sent with the entry's own header, as the typed error.
fn unauthorized() -> McpError {
    McpError::Unauthorized("check the Authorization header".to_owned())
}

/// True when `error` is a 401 from the Streamable HTTP transport. The plain client reports it
/// as an unexpected response whose text starts with the status; the OAuth client as
/// `AuthRequired`.
fn is_unauthorized(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    match error.downcast_ref::<StreamableHttpError<reqwest::Error>>() {
        Some(StreamableHttpError::AuthRequired(_)) => true,
        Some(StreamableHttpError::UnexpectedServerResponse(text)) => text.starts_with("HTTP 401"),
        _ => false,
    }
}

/// Maps a failed initialize. A 401 becomes [`McpError::AuthRequired`], or
/// [`McpError::Unauthorized`] when the entry sends its own `Authorization` header.
fn connect_error(server: &str, error: ClientInitializeError, own_auth: bool) -> McpError {
    if let ClientInitializeError::TransportError {
        error: transport, ..
    } = &error
    {
        if own_auth && is_unauthorized(&*transport.error) {
            return unauthorized();
        }
    }
    let challenge = match &error {
        ClientInitializeError::TransportError { error, .. } => auth_challenge(&*error.error),
        _ => None,
    };
    match challenge {
        Some(www_authenticate) => McpError::AuthRequired {
            server: server.to_owned(),
            www_authenticate,
        },
        None => McpError::Connect(error.to_string()),
    }
}

/// The `WWW-Authenticate` challenge in a 401 from the Streamable HTTP
/// transport, if `error` is one.
fn auth_challenge(error: &(dyn std::error::Error + Send + Sync + 'static)) -> Option<String> {
    match error.downcast_ref::<StreamableHttpError<reqwest::Error>>()? {
        StreamableHttpError::AuthRequired(required) => {
            Some(required.www_authenticate_header.clone())
        }
        _ => None,
    }
}

/// Runs `fut` with a deadline of `timeout`.
async fn bounded_by<T>(
    timeout: Duration,
    fut: impl Future<Output = Result<T, McpError>>,
) -> Result<T, McpError> {
    tokio::time::timeout(timeout, fut)
        .await
        .unwrap_or(Err(McpError::Timeout(timeout)))
}

/// Tells the server to stop request `id`. Best effort, with its own short deadline.
async fn notify_cancelled(peer: &Peer<RoleClient>, id: RequestId, reason: &str) {
    let params = CancelledNotificationParam::new(Some(id), Some(reason.to_owned()));
    let _ = tokio::time::timeout(CANCEL_NOTIFY_TIMEOUT, peer.notify_cancelled(params)).await;
}

/// Maps an rmcp error. A dropped connection is `Disconnected` so callers can
/// tell it apart; a 401 is `AuthRequired`, or `Unauthorized` with an own `Authorization` header.
fn map_service(server: &str, error: ServiceError, own_auth: bool) -> McpError {
    match error {
        ServiceError::TransportClosed => McpError::Disconnected("the connection closed".to_owned()),
        ServiceError::TransportSend(error) if own_auth && is_unauthorized(&*error.error) => {
            unauthorized()
        }
        ServiceError::TransportSend(error) => match auth_challenge(&*error.error) {
            Some(www_authenticate) => McpError::AuthRequired {
                server: server.to_owned(),
                www_authenticate,
            },
            None => McpError::Protocol(format!(
                "the request could not be sent: {}",
                root_cause(&*error.error)
            )),
        },
        ServiceError::Timeout { timeout } => McpError::Timeout(timeout),
        ServiceError::McpError(error) => McpError::Rpc(error.message.to_string()),
        other => McpError::Protocol(other.to_string()),
    }
}

/// Locks a std mutex, ignoring poisoning: the maps hold no invariants a panic
/// could break.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
