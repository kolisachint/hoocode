//! REST video endpoints: the video-only APIs (`hoocode_ai_types::VIDEO_ONLY_APIS`).
//!
//! A video is a job, so there is no stream: [`create`] sends it once, [`poll`] reads it by id
//! and [`download`] fetches the finished file without the key. [`estimate`] asks what a job
//! would cost. No call retries, and no error carries the key or a URL.
//!
//! A new provider is a module here, a [`Backend`] arm and an entry in `VIDEO_ONLY_APIS`.

mod magic_hour;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::time::Duration;

use hoocode_ai_types::{
    AbortSignal, Model, SignedUrl, VideoCost, VideoError, VideoJob, VideoPoll, VideoRequest,
};
use serde_json::Value;

use crate::download::{self, read_body, BodyError, Guard, Limits};
use crate::http_error;

/// The most bytes of an API reply read.
const REPLY_MAX: usize = 1024 * 1024;

/// The most characters of a provider's own message kept.
const MESSAGE_MAX: usize = 300;

/// The bounds of the finished file's download.
const DOWNLOAD: Limits = Limits {
    max: 64 * 1024 * 1024,
    timeout: Duration::from_secs(240),
    failed: "video download failed",
};

#[derive(Debug, Clone, Copy)]
enum Backend {
    MagicHour,
}

fn backend(api: &str) -> Result<Backend, VideoError> {
    match api {
        "magic-hour-videos" => Ok(Backend::MagicHour),
        _ => Err(VideoError::refused(format!("Not a video API: {api}"))),
    }
}

/// Where a model's video calls go and with what credentials.
#[derive(Clone)]
pub struct Endpoint {
    pub model: Model,
    pub api_key: String,
    /// The model's and the user's own request headers. Sent to the API only.
    pub headers: HashMap<String, String>,
}

/// One JSON call to a provider.
struct Call<'a> {
    client: reqwest::Client,
    endpoint: &'a Endpoint,
}

/// A call that got no usable reply.
struct Refusal {
    /// The HTTP status, when there was a reply.
    status: Option<u16>,
    /// The request never reached the provider.
    unsent: bool,
    message: String,
}

impl Refusal {
    /// The error of a read (estimate, poll): it changes nothing at the provider.
    fn read(self) -> VideoError {
        VideoError {
            transient: self.status.is_none_or(|s| s == 429 || s >= 500),
            message: self.message,
            ..VideoError::default()
        }
    }

    /// The error of the call that creates a job. Only a request that never left, or one the
    /// provider refused as wrong (a 4xx that is not a timeout or a conflict), made no job.
    fn create(self) -> VideoError {
        let refused = self
            .status
            .is_some_and(|s| (400..500).contains(&s) && s != 408 && s != 409);
        VideoError {
            may_have_created: !self.unsent && !refused,
            message: self.message,
            ..VideoError::default()
        }
    }
}

impl<'a> Call<'a> {
    fn new(endpoint: &'a Endpoint, timeout: Duration) -> Result<Self, VideoError> {
        // No redirects: a redirected POST would be a second create, and the key must not
        // follow to another address.
        let client = hoocode_ai_util::tls::http_client_builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|e| VideoError::refused(format!("http client: {e}")))?;
        Ok(Self { client, endpoint })
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{path}",
            self.endpoint.model.base_url.trim_end_matches('/')
        )
    }

    fn redact(&self, text: &str) -> String {
        redact(text, &self.endpoint.api_key)
    }

    /// Sends the request with the key and returns the JSON reply.
    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value, Refusal> {
        let mut request = request.bearer_auth(&self.endpoint.api_key);
        for (name, value) in &self.endpoint.headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|e| Refusal {
            status: None,
            unsent: e.is_connect() || e.is_builder(),
            message: self.redact(&format!(
                "connection to the video provider failed: {}",
                e.without_url()
            )),
        })?;
        let status = response.status().as_u16();
        let failed = |message: String| Refusal {
            status: Some(status),
            unsent: false,
            message,
        };
        let body = read_body(response, REPLY_MAX).await.map_err(|e| {
            failed(match e {
                BodyError::TooLarge => "the video provider's reply is too large".into(),
                BodyError::Transport(e) => self.redact(&format!(
                    "connection to the video provider failed: {}",
                    e.without_url()
                )),
            })
        });
        // A dropped body is not an answer: a read may be tried again.
        let body = body.map_err(|mut refusal| {
            if (200..300).contains(&status) {
                refusal.status = None;
            }
            refusal
        })?;
        let body = String::from_utf8_lossy(&body);
        if !(200..300).contains(&status) {
            return Err(failed(self.redact(&http_error(status, &body))));
        }
        serde_json::from_str(&body)
            .map_err(|e| failed(format!("the video provider's reply was not JSON: {e}")))
    }
}

/// The provider's words as they may be shown and saved: no key, no URL, no control
/// characters, at most [`MESSAGE_MAX`] characters.
fn redact(text: &str, api_key: &str) -> String {
    let text = if api_key.is_empty() {
        text.to_owned()
    } else {
        text.replace(api_key, "[key]")
    };
    let clean: String = text
        .split_whitespace()
        .map(|word| if word.contains("://") { "[url]" } else { word })
        .collect::<Vec<_>>()
        .join(" ");
    clean
        .chars()
        .filter(|c| !c.is_control())
        .take(MESSAGE_MAX)
        .collect()
}

/// What `request` would cost. Free to ask, and needs no source picture.
pub async fn estimate(
    endpoint: &Endpoint,
    request: &VideoRequest,
    image_to_video: bool,
) -> Result<Option<VideoCost>, VideoError> {
    match backend(&endpoint.model.api)? {
        Backend::MagicHour => {
            let call = Call::new(endpoint, Duration::from_secs(10))?;
            magic_hour::estimate(&call, request, image_to_video).await
        }
    }
}

/// Makes the job: uploads the source picture when there is one, then sends one create call.
/// `abort` is looked at only before the create call; once it is sent it is left to finish, so
/// the job id is never lost.
pub async fn create(
    endpoint: &Endpoint,
    request: VideoRequest,
    abort: &AbortSignal,
) -> Result<VideoJob, VideoError> {
    create_guarded(endpoint, request, abort, Guard::PUBLIC).await
}

async fn create_guarded(
    endpoint: &Endpoint,
    request: VideoRequest,
    abort: &AbortSignal,
    guard: Guard,
) -> Result<VideoJob, VideoError> {
    match backend(&endpoint.model.api)? {
        Backend::MagicHour => {
            let call = Call::new(endpoint, Duration::from_secs(60))?;
            magic_hour::create(&call, request, abort, guard).await
        }
    }
}

/// Where the job `id` is.
pub async fn poll(endpoint: &Endpoint, id: &str) -> Result<VideoPoll, VideoError> {
    // The id goes into the path, and it may come from a record on disk.
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(VideoError::refused("the job id is not valid"));
    }
    match backend(&endpoint.model.api)? {
        Backend::MagicHour => {
            let call = Call::new(endpoint, Duration::from_secs(30))?;
            magic_hour::poll(&call, id).await
        }
    }
}

/// The finished file, fetched without the key.
pub async fn download(url: &SignedUrl) -> Result<Vec<u8>, VideoError> {
    download_guarded(url, Guard::PUBLIC).await
}

async fn download_guarded(url: &SignedUrl, guard: Guard) -> Result<Vec<u8>, VideoError> {
    download::download(&url.0, guard, DOWNLOAD)
        .await
        .map_err(|message| {
            // A refused or missing file, or one past the cap, will not be had by trying again.
            // Anything else may work: a later poll gives a fresh URL.
            let permanent = ["HTTP 403", "HTTP 404", "the file is too large"]
                .iter()
                .any(|end| message.ends_with(end));
            VideoError {
                message: redact(&message, ""),
                transient: !permanent,
                ..VideoError::default()
            }
        })
}
