//! Why an image failed, and the text the model reads. Every failure ends with ` Not retried.`
//! and keeps the provider's own message (max 300 characters, control characters removed).

use hoocode_code_task_store::TaskStatus;

/// The most characters of a provider's message the model is shown.
pub const PROVIDER_MESSAGE_MAX: usize = 300;

/// Why a run ended without an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Quota, credit or rate limit.
    Quota,
    /// The login for the provider was refused (401, 403, expired token).
    Login,
    /// The provider's policy, safety or moderation refused the prompt.
    Policy,
    /// A 400: the request itself was refused.
    Rejected,
    /// The model finished without an image.
    NoImage,
    /// Our own run timeout passed.
    Timeout,
    /// The connection dropped or the provider timed out.
    Dropped,
    /// The user (or the session) aborted the run.
    Cancelled,
    /// Anything else the provider reported.
    Error,
}

impl Reason {
    /// The row's note in the task panel: a short reason.
    pub fn note(self) -> &'static str {
        match self {
            Reason::Quota => "quota or rate limit",
            Reason::Login => "login refused",
            Reason::Policy => "refused by the provider",
            Reason::Rejected => "request rejected",
            Reason::NoImage => "no image in the answer",
            Reason::Timeout => "timed out",
            Reason::Dropped => "connection dropped",
            Reason::Cancelled => "cancelled",
            Reason::Error => "provider error",
        }
    }

    /// The row's status: a cancel is `Cancelled`, every other reason `Failed`.
    pub fn status(self) -> TaskStatus {
        match self {
            Reason::Cancelled => TaskStatus::Cancelled,
            _ => TaskStatus::Failed,
        }
    }
}

/// A failed run: why, and the sentence the model reads (without the id or ` Not retried.`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub body: String,
}

impl Failure {
    /// A failure with no provider text: our own checks, the model resolver, the file system.
    pub fn plain(reason: Reason, body: impl Into<String>) -> Self {
        Self {
            reason,
            body: body.into(),
        }
    }
}

/// The text as one sentence: trimmed, with a full stop when it has no final punctuation.
pub fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        "the run failed.".to_owned()
    } else if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// `img-2 failed: <body> Not retried.` The body is read as one sentence first.
pub fn failed_text(id: &str, body: &str) -> String {
    format!("{id} failed: {} Not retried.", sentence(body))
}

/// The provider's message as the model reads it: control characters removed, at most
/// [`PROVIDER_MESSAGE_MAX`] characters.
pub fn clean_provider_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(PROVIDER_MESSAGE_MAX)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn contains_any(message: &str, words: &[&str]) -> bool {
    words.iter().any(|word| message.contains(word))
}

/// Whether the status number `code` is in `message` as a whole number: `429` matches in
/// `HTTP 429` but not in a request id such as `4290123` or `x1429`.
fn has_status(message: &str, code: &str) -> bool {
    let bytes = message.as_bytes();
    message.match_indices(code).any(|(at, _)| {
        let before = at.checked_sub(1).and_then(|i| bytes.get(i));
        let after = bytes.get(at + code.len());
        !before.is_some_and(u8::is_ascii_digit) && !after.is_some_and(u8::is_ascii_digit)
    })
}

/// Words that are in `message`, or status numbers that are (as whole numbers).
fn mentions(message: &str, words: &[&str], codes: &[&str]) -> bool {
    contains_any(message, words) || codes.iter().any(|code| has_status(message, code))
}

/// The class of a provider's error message. Policy is checked before login: a policy refusal
/// can come with a 403. Words are matched in lower case; status numbers only as whole numbers.
pub fn classify(message: &str) -> Reason {
    let lower = message.to_lowercase();
    if contains_any(
        &lower,
        &[
            "policy",
            "safety",
            "moderation",
            "flagged",
            "content filter",
            "content_filter",
        ],
    ) {
        Reason::Policy
    } else if mentions(
        &lower,
        &[
            "usage limit",
            "quota",
            "rate limit",
            "rate_limit",
            "ratelimit",
            "too many requests",
            "insufficient",
            "out of credit",
            "credit balance",
            "billing",
            "payment required",
        ],
        &["429", "402"],
    ) {
        Reason::Quota
    } else if mentions(
        &lower,
        &[
            "unauthorized",
            "forbidden",
            "token expired",
            "expired token",
            "invalid api key",
            "invalid_api_key",
            "api key",
            "authentication",
        ],
        &["401", "403"],
    ) {
        Reason::Login
    } else if mentions(
        &lower,
        &["bad request", "invalid_request", "invalid request"],
        &["400"],
    ) {
        Reason::Rejected
    } else if contains_any(
        &lower,
        &[
            "timed out",
            "timeout",
            "deadline",
            "connection",
            "reset",
            "broken pipe",
            "eof",
            "dropped",
            "network",
            "socket",
        ],
    ) {
        Reason::Dropped
    } else {
        Reason::Error
    }
}

/// The failure for a provider error string: the class sentence, with the provider's message.
pub fn from_provider(provider: &str, message: &str) -> Failure {
    let detail = clean_provider_text(message);
    let reason = classify(message);
    let body = match reason {
        Reason::Quota => with_detail(
            "quota or rate limit reached. Do not try again now; tell the user.".into(),
            &detail,
        ),
        Reason::Login => with_detail(
            format!("the login for {provider} was refused. Ask the user to run /login."),
            &detail,
        ),
        Reason::Policy => with_detail(
            "the provider refused this prompt. Do not send the same prompt again.".into(),
            &detail,
        ),
        Reason::Rejected => with_detail("the provider rejected the request.".into(), &detail),
        Reason::Dropped => with_detail(
            "the connection to the provider failed. The provider may still have counted it.".into(),
            &detail,
        ),
        _ => with_detail("the provider returned an error.".into(), &detail),
    };
    Failure { reason, body }
}

fn with_detail(sentence: String, detail: &str) -> String {
    if detail.is_empty() {
        sentence
    } else {
        format!("{sentence} Provider message: \"{detail}\".")
    }
}

/// The model answered without an image. Its text, if any, is shown; a model that answers
/// in text may have used quota.
pub fn no_image(text: &str) -> Failure {
    let said = clean_provider_text(text);
    let body = if said.is_empty() {
        "the model answered without an image. This may have used quota.".to_owned()
    } else {
        format!(
            "the model answered without an image. It said: \"{said}\". This may have used quota."
        )
    };
    Failure::plain(Reason::NoImage, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_is_checked_before_login_so_a_403_policy_is_not_auth() {
        assert_eq!(
            classify("403 Forbidden: content policy violation"),
            Reason::Policy
        );
        assert_eq!(classify("403 Forbidden"), Reason::Login);
        assert_eq!(classify("401 invalid_api_key"), Reason::Login);
    }

    #[test]
    fn status_numbers_match_only_as_whole_numbers() {
        assert_eq!(classify("HTTP 429: slow down"), Reason::Quota);
        assert_eq!(classify("status=403"), Reason::Login);
        assert_eq!(classify("error 400"), Reason::Rejected);
        assert_eq!(classify("request 4290123 failed"), Reason::Error);
        assert_eq!(classify("request id 14012"), Reason::Error);
        assert_eq!(classify("trace 1400ms"), Reason::Error);
        assert_eq!(classify("req_4001"), Reason::Error);
        assert_eq!(classify("x1429"), Reason::Error);
    }

    #[test]
    fn each_class_has_its_sentence() {
        let quota = from_provider("p", "429 rate limit exceeded");
        assert_eq!(quota.reason, Reason::Quota);
        assert!(quota
            .body
            .starts_with("quota or rate limit reached. Do not try again now; tell the user."));
        let login = from_provider("opencode-go", "token expired");
        assert!(login
            .body
            .starts_with("the login for opencode-go was refused. Ask the user to run /login."));
        let policy = from_provider("p", "safety system blocked it");
        assert!(policy
            .body
            .starts_with("the provider refused this prompt. Do not send the same prompt again."));
        let rejected = from_provider("p", "400 bad size");
        assert_eq!(
            rejected.body,
            "the provider rejected the request. Provider message: \"400 bad size\"."
        );
        let dropped = from_provider("p", "connection reset by peer");
        assert_eq!(dropped.reason, Reason::Dropped);
        assert!(dropped.body.contains("may still have counted it"));
        assert_eq!(from_provider("p", "weird").reason, Reason::Error);
    }

    #[test]
    fn provider_text_loses_control_characters_and_is_capped() {
        let raw = format!("line\u{7}one\n{}", "x".repeat(400));
        let clean = clean_provider_text(&raw);
        assert!(!clean.chars().any(|c| c.is_control()));
        assert_eq!(clean.chars().count(), PROVIDER_MESSAGE_MAX);
    }

    #[test]
    fn no_image_shows_the_text_when_there_is_some() {
        let with_text = no_image("I cannot draw that.");
        assert_eq!(
            with_text.body,
            "the model answered without an image. It said: \"I cannot draw that.\". This may have used quota."
        );
        let bare = no_image("  ");
        assert_eq!(
            bare.body,
            "the model answered without an image. This may have used quota."
        );
        assert_eq!(failed_text("img-2", &bare.body), "img-2 failed: the model answered without an image. This may have used quota. Not retried.");
    }

    #[test]
    fn every_failure_reads_as_full_sentences_before_not_retried() {
        let rejected = from_provider("p", "400 bad size");
        assert_eq!(
            failed_text("img-1", &rejected.body),
            "img-1 failed: the provider rejected the request. Provider message: \"400 bad size\". Not retried."
        );
        assert_eq!(
            failed_text("img-1", "the source image is bad"),
            "img-1 failed: the source image is bad. Not retried."
        );
        assert_eq!(
            failed_text("img-1", "it stopped!"),
            "img-1 failed: it stopped! Not retried."
        );
        assert_eq!(sentence("  it stopped  "), "it stopped.");
        assert_eq!(sentence("  "), "the run failed.");
    }

    #[test]
    fn only_a_cancel_is_cancelled_in_the_panel() {
        assert_eq!(Reason::Cancelled.status(), TaskStatus::Cancelled);
        assert_eq!(Reason::Quota.status(), TaskStatus::Failed);
    }
}
