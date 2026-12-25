//! What the `Video` tool and a video backend say to each other. A video is a job: it is
//! estimated, created, then polled by id, and its file is downloaded from a short-lived URL.

use std::fmt;

/// The source picture of an image-to-video request.
#[derive(Clone, PartialEq, Eq)]
pub struct VideoSource {
    pub bytes: Vec<u8>,
    /// `image/png`, `image/jpeg` or `image/webp`.
    pub media_type: String,
}

impl fmt::Debug for VideoSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "VideoSource({}, {} bytes)",
            self.media_type,
            self.bytes.len()
        )
    }
}

/// One video to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRequest {
    /// A short label the provider shows in its own project list.
    pub name: String,
    pub prompt: String,
    pub seconds: u32,
    /// `480p`.
    pub resolution: String,
    /// `16:9`. `None` with a source: the video follows the picture.
    pub aspect_ratio: Option<String>,
    pub source: Option<VideoSource>,
    /// Sent with the create call, so the provider can refuse a second job for it.
    pub idempotency_key: String,
}

/// What a video costs, in the provider's own unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VideoCost {
    Credits(u64),
    Usd(f64),
    Free,
}

impl fmt::Display for VideoCost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VideoCost::Credits(1) => f.write_str("1 credit"),
            VideoCost::Credits(n) => write!(f, "{n} credits"),
            VideoCost::Usd(usd) => write!(f, "${usd:.2}"),
            VideoCost::Free => f.write_str("nothing (free)"),
        }
    }
}

/// A URL that carries its own access (a signature). It is never printed, saved or logged.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedUrl(pub String);

impl fmt::Debug for SignedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignedUrl(redacted)")
    }
}

/// A job the provider accepted.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoJob {
    pub id: String,
    pub cost: Option<VideoCost>,
}

/// Where a job is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoState {
    Queued,
    Rendering,
    /// Finished; `url` is the file.
    Complete {
        url: SignedUrl,
    },
    /// The provider failed the job, with its own words.
    Failed(String),
    Canceled,
}

/// One answer to a poll.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoPoll {
    pub state: VideoState,
    /// What the job is charged now (a failed job may be refunded).
    pub cost: Option<VideoCost>,
}

/// Why a video call failed. `message` holds no key and no URL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoError {
    pub message: String,
    /// The same call may work later (a network error, 429 or 5xx). Only polls and downloads
    /// act on it: a create is never sent again.
    pub transient: bool,
    /// The provider may have accepted the job and charged for it.
    pub may_have_created: bool,
    /// Stopped by the user before the job was sent.
    pub cancelled: bool,
}

impl VideoError {
    /// A failure that means no job was made.
    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }
}

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for VideoError {}
