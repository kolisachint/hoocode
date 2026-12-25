//! Fetching an image from a URL a provider's reply names. The URL is not trusted: https
//! only, no key, a size cap, and no private, loopback or link-local address, checked
//! after DNS resolution on the first request and on every redirect. The connection goes
//! to the checked addresses, so a second lookup cannot answer differently. (Behind a
//! proxy the proxy resolves the name; the check still runs first.)

use std::net::{IpAddr, SocketAddr};

use reqwest::Url;

use super::{read_capped, DEFAULT_TIMEOUT};

/// The most bytes read from a result URL.
const DOWNLOAD_MAX: usize = 20 * 1024 * 1024;

/// The most redirects followed.
const REDIRECTS_MAX: usize = 5;

/// What every failure starts with. The `Image` tool reads it to tell a failed download
/// from a refused login.
const FAILED: &str = "image download failed";

/// What a URL may be. Tests loosen it to reach a local server.
#[derive(Debug, Clone, Copy)]
pub(super) struct Guard {
    pub(super) https_only: bool,
    pub(super) allow_loopback: bool,
}

impl Guard {
    pub(super) const PUBLIC: Self = Self {
        https_only: true,
        allow_loopback: false,
    };

    /// The addresses `url` may be fetched from: every one its host resolves to must be
    /// public.
    async fn check(self, url: &Url) -> Result<Vec<SocketAddr>, String> {
        match url.scheme() {
            "https" => {}
            "http" if !self.https_only => {}
            _ => return Err(format!("{FAILED}: the URL is not https")),
        }
        let host = url
            .host_str()
            .ok_or_else(|| format!("{FAILED}: the URL has no host"))?
            .trim_start_matches('[')
            .trim_end_matches(']');
        let port = url.port_or_known_default().unwrap_or(443);
        let addresses: Vec<SocketAddr> = match host.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| format!("{FAILED}: the host does not resolve"))?
                .collect(),
        };
        let blocked = addresses
            .iter()
            .find_map(|a| hoocode_ai_util::net::blocked_reason(a.ip(), self.allow_loopback));
        match blocked {
            Some(reason) => Err(format!("{FAILED}: the URL points to a {reason} address")),
            None if addresses.is_empty() => Err(format!("{FAILED}: the host does not resolve")),
            None => Ok(addresses),
        }
    }
}

/// The bytes at `url`.
pub(super) async fn download(url: &str, guard: Guard) -> Result<Vec<u8>, String> {
    let mut url = Url::parse(url).map_err(|_| format!("{FAILED}: the URL does not parse"))?;
    for _ in 0..=REDIRECTS_MAX {
        let addresses = guard.check(&url).await?;
        let host = url.host_str().unwrap_or_default().to_string();
        let client = hoocode_ai_util::tls::http_client_builder()
            .timeout(DEFAULT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addresses)
            .build()
            .map_err(|e| format!("{FAILED}: {e}"))?;
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| format!("{FAILED}: {}", e.without_url()))?;
        let status = response.status();
        if status.is_redirection() {
            url = response
                .headers()
                .get("location")
                .and_then(|l| l.to_str().ok())
                .and_then(|l| url.join(l).ok())
                .ok_or_else(|| format!("{FAILED}: a redirect without a usable location"))?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("{FAILED}: HTTP {}", status.as_u16()));
        }
        return read_capped(response, DOWNLOAD_MAX)
            .await
            .map_err(|e| format!("{FAILED}: {e}"));
    }
    Err(format!("{FAILED}: too many redirects"))
}
