//! Fetching a file from a URL a provider's reply names. The URL is not trusted: https
//! only, no key, a size cap, and no private, loopback or link-local address, checked
//! after DNS resolution on the first request and on every redirect. The connection goes
//! to the checked addresses, so a second lookup cannot answer differently. (Behind a
//! proxy the proxy resolves the name; the check still runs first.)

use std::net::{IpAddr, SocketAddr};

use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;

/// The most redirects followed.
const REDIRECTS_MAX: usize = 5;

/// The bounds of one fetch.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// The most bytes read.
    pub(crate) max: usize,
    pub(crate) timeout: Duration,
    /// What every failure starts with. The media tools read it to tell a failed download
    /// from a refused login.
    pub(crate) failed: &'static str,
}

/// A body that was not read.
#[derive(Debug)]
pub(crate) enum BodyError {
    TooLarge,
    Transport(reqwest::Error),
}

/// The body, read in chunks and refused past `max` bytes.
pub(crate) async fn read_body(
    response: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, BodyError> {
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(BodyError::Transport)?;
        if bytes.len() + chunk.len() > max {
            return Err(BodyError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// What a URL may be. Tests loosen it to reach a local server.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Guard {
    pub(crate) https_only: bool,
    pub(crate) allow_loopback: bool,
}

impl Guard {
    pub(crate) const PUBLIC: Self = Self {
        https_only: true,
        allow_loopback: false,
    };

    /// The addresses `url` may be fetched from: every one its host resolves to must be
    /// public.
    pub(crate) async fn check(self, url: &Url, failed: &str) -> Result<Vec<SocketAddr>, String> {
        match url.scheme() {
            "https" => {}
            "http" if !self.https_only => {}
            _ => return Err(format!("{failed}: the URL is not https")),
        }
        let host = url
            .host_str()
            .ok_or_else(|| format!("{failed}: the URL has no host"))?
            .trim_start_matches('[')
            .trim_end_matches(']');
        let port = url.port_or_known_default().unwrap_or(443);
        let addresses: Vec<SocketAddr> = match host.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| format!("{failed}: the host does not resolve"))?
                .collect(),
        };
        let blocked = addresses
            .iter()
            .find_map(|a| hoocode_ai_util::net::blocked_reason(a.ip(), self.allow_loopback));
        match blocked {
            Some(reason) => Err(format!("{failed}: the URL points to a {reason} address")),
            None if addresses.is_empty() => Err(format!("{failed}: the host does not resolve")),
            None => Ok(addresses),
        }
    }
}

/// A client for `url` that connects only to the checked addresses and follows no redirect.
pub(crate) fn pinned_client(
    url: &Url,
    addresses: &[SocketAddr],
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    let host = url.host_str().unwrap_or_default().to_string();
    hoocode_ai_util::tls::http_client_builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(&host, addresses)
        .build()
        .map_err(|e| format!("http client: {e}"))
}

/// The bytes at `url`.
pub(crate) async fn download(url: &str, guard: Guard, limits: Limits) -> Result<Vec<u8>, String> {
    let failed = limits.failed;
    let mut url = Url::parse(url).map_err(|_| format!("{failed}: the URL does not parse"))?;
    for _ in 0..=REDIRECTS_MAX {
        let addresses = guard.check(&url, failed).await?;
        let client = pinned_client(&url, &addresses, limits.timeout)
            .map_err(|e| format!("{failed}: {e}"))?;
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| format!("{failed}: {}", e.without_url()))?;
        let status = response.status();
        if status.is_redirection() {
            url = response
                .headers()
                .get("location")
                .and_then(|l| l.to_str().ok())
                .and_then(|l| url.join(l).ok())
                .ok_or_else(|| format!("{failed}: a redirect without a usable location"))?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("{failed}: HTTP {}", status.as_u16()));
        }
        return read_body(response, limits.max).await.map_err(|e| match e {
            BodyError::TooLarge => format!("{failed}: the file is too large"),
            BodyError::Transport(e) => format!("{failed}: {}", e.without_url()),
        });
    }
    Err(format!("{failed}: too many redirects"))
}
