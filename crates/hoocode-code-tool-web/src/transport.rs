//! The HTTP side of the web tools. webtools sends one request per hop and never follows a
//! redirect itself, so every hop passes the same steps here:
//!
//! 1. The scheme and a literal address are checked. Nothing is resolved yet.
//! 2. The session's permission gate is asked, once per origin in a call.
//! 3. The host is resolved and every address is checked (the SSRF block).
//! 4. The request connects to those addresses only, so a second lookup cannot answer with a
//!    private one.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hoocode_ai_util::net::{resolve_and_check, system_resolver, CheckError, Resolve};
use webfetch_core::content_encoding::{coding_of, read_capped, ACCEPT_ENCODING};
use webfetch_core::http::{ERROR_BODY_CAP, MAX_BODY_BYTES, USER_AGENT};
use webfetch_core::transport::{HttpRequest, HttpResponse, Method, Transport, TransportError};

use crate::args::{check_url, PUBLIC_ONLY};

/// The permission side of one tool call.
pub trait WebGate: Send + Sync {
    /// Whether the call may reach the origin of `url`; `Err` is the reason it may not.
    fn check(&self, url: &str) -> Result<(), String>;
}

/// The transport of one tool call, under one deadline for the whole call.
pub struct GatedTransport {
    gate: Arc<dyn WebGate>,
    resolve: Resolve,
    allow_loopback: bool,
    deadline: Instant,
    /// Milliseconds spent waiting for the gate (the user may be answering a prompt).
    waited: AtomicU64,
}

impl GatedTransport {
    /// A transport whose requests may run for `limit` from now. `allow_loopback` is for tests.
    pub fn new(gate: Arc<dyn WebGate>, allow_loopback: bool, limit: Duration) -> Self {
        Self {
            gate,
            resolve: system_resolver(),
            allow_loopback,
            deadline: Instant::now() + limit,
            waited: AtomicU64::new(0),
        }
    }

    /// The same, with lookups answered by `resolve`.
    pub fn with_resolver(mut self, resolve: Resolve) -> Self {
        self.resolve = resolve;
        self
    }

    /// How long the call's requests waited for the gate.
    pub(crate) fn waited(&self) -> Duration {
        Duration::from_millis(self.waited.load(Ordering::Relaxed))
    }

    /// The time left for requests. Waiting for the gate does not use it up.
    fn remaining(&self) -> Duration {
        (self.deadline + self.waited()).saturating_duration_since(Instant::now())
    }

    async fn send_checked(&self, req: HttpRequest) -> Result<HttpResponse, TransportError> {
        let refused = |reason: String| TransportError::Other(format!("request refused: {reason}"));
        let (url, target) = check_url(&req.url, self.allow_loopback).map_err(refused)?;
        // The gate may wait for the user, so it runs on a blocking thread.
        let gate = self.gate.clone();
        let asked = req.url.clone();
        let asking = Instant::now();
        let answer = blocking(move || gate.check(&asked)).await;
        let took = u64::try_from(asking.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.waited.fetch_add(took, Ordering::Relaxed);
        answer?.map_err(refused)?;

        let timeout = match self.remaining() {
            left if left.is_zero() => return Err(TransportError::Timeout(req.url)),
            left => req.timeout.map_or(left, |t| t.min(left)),
        };
        let send = async {
            let host = target.host.clone();
            let resolve = self.resolve.clone();
            let allow_loopback = self.allow_loopback;
            let addrs =
                blocking(move || resolve_and_check(&target, allow_loopback, resolve.as_ref()))
                    .await?
                    .map_err(|error| match error {
                        CheckError::Dns(reason) => TransportError::Connect(dns_error(reason)),
                        CheckError::Blocked(reason) => refused(format!("{reason}. {PUBLIC_ONLY}")),
                    })?;
            // A proxy would do its own lookup, past the check above.
            let client = hoocode_ai_util::tls::http_client_builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(USER_AGENT)
                .resolve_to_addrs(&host, &addrs)
                .build()
                .map_err(|e| TransportError::Other(format!("cannot build HTTP client: {e}")))?;
            request(&client, url, &req).await
        };
        match tokio::time::timeout(timeout, send).await {
            Ok(result) => result,
            Err(_) => Err(TransportError::Timeout(req.url.clone())),
        }
    }
}

impl Transport for GatedTransport {
    async fn send(&self, req: HttpRequest) -> Result<HttpResponse, TransportError> {
        self.send_checked(req).await
    }

    async fn sleep(&self, d: Duration) {
        tokio::time::sleep(d.min(self.remaining())).await;
    }
}

/// Runs `work` on a blocking thread.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, TransportError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| TransportError::Other(format!("request stopped: {e}")))
}

/// A failed lookup, with the usual reason for one behind a proxy.
fn dns_error(reason: String) -> String {
    let proxied = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if proxied {
        format!("{reason}. This machine uses a proxy, and the web tools do not go through one.")
    } else {
        reason
    }
}

/// The innermost cause, which names what failed: reqwest's own text stops at the top level.
fn root_cause(error: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    let text = cause.to_string();
    match text.split_once(" (os error ") {
        Some((text, _)) => text.to_owned(),
        None => text,
    }
}

fn send_error(error: reqwest::Error, url: &str) -> TransportError {
    if error.is_timeout() {
        TransportError::Timeout(url.to_owned())
    } else if error.is_connect() || error.is_request() {
        TransportError::Connect(format!("cannot reach {url}: {}", root_cause(&error)))
    } else {
        TransportError::Other(format!("cannot read {url}: {}", root_cause(&error)))
    }
}

async fn request(
    client: &reqwest::Client,
    url: reqwest::Url,
    req: &HttpRequest,
) -> Result<HttpResponse, TransportError> {
    let mut builder = match req.method {
        Method::Get => client.get(url),
        Method::Post => client.post(url),
    };
    if !req
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("accept-encoding"))
    {
        builder = builder.header("accept-encoding", ACCEPT_ENCODING);
    }
    for (name, value) in &req.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    if let Some(body) = &req.body {
        builder = builder.body(body.clone());
    }
    let mut response = builder.send().await.map_err(|e| send_error(e, &req.url))?;
    let status = response.status().as_u16();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    // A redirect's body is never used. An error's body is only for its message.
    let cap = match status {
        300..=399 => 0,
        400..=599 => ERROR_BODY_CAP,
        _ => MAX_BODY_BYTES,
    };
    let mut raw: Vec<u8> = Vec::new();
    while raw.len() < cap {
        match response
            .chunk()
            .await
            .map_err(|e| send_error(e, &req.url))?
        {
            Some(chunk) => raw.extend_from_slice(&chunk),
            None => break,
        }
    }
    let cut = raw.len() >= cap;
    raw.truncate(cap);
    let coding = coding_of(
        headers
            .iter()
            .filter(|(name, _)| name == "content-encoding")
            .map(|(_, value)| value.as_str()),
    )
    .map_err(|other| {
        TransportError::Other(format!(
            "cannot read a body sent as content-encoding {other}"
        ))
    })?;
    // A body cut at the cap cannot be decoded whole, and a page that large says nothing useful.
    let body = match read_capped(raw.as_slice(), coding, cap) {
        Ok(body) => body,
        Err(_) if cut && status >= 300 => Vec::new(),
        Err(e) => {
            return Err(TransportError::Other(format!(
                "cannot decode the body: {e}"
            )))
        }
    };
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}
