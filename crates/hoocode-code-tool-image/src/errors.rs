//! Why an image failed, and the text the model reads. Every failure ends with ` Not retried.`
//! and keeps the provider's own message (max 300 characters, control characters removed).

use hoocode_code_task_store::TaskStatus;
use serde_json::Value;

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
    /// The answer had no image, and the provider gave no error.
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
    /// The provider's own message, cleaned. Empty when it gave none.
    pub provider_message: String,
}

impl Failure {
    /// A failure with no provider text: our own checks, the model resolver, the file system.
    pub fn plain(reason: Reason, body: impl Into<String>) -> Self {
        Self {
            reason,
            body: body.into(),
            provider_message: String::new(),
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
        !before.is_some_and(u8::is_ascii_digit) && !after.is_some_and(u8::is_ascii_alphanumeric)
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
    } else if lower.starts_with("image download failed")
        || lower.starts_with("video download failed")
        || lower.starts_with("image upload failed")
    {
        // The URL refused us, not the provider: its status says nothing about the login.
        Reason::Error
    } else if mentions(
        &lower,
        &[
            "usage limit",
            "quota",
            "rate limit",
            "rate_limit",
            "ratelimit",
            "too many requests",
            "insufficient credit",
            "insufficient balance",
            "insufficient funds",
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
            "the provider refused this prompt. Do not send it again or reword it to get around the refusal; tell the user.".into(),
            &detail,
        ),
        Reason::Rejected => with_detail("the provider rejected the request.".into(), &detail),
        Reason::Dropped => with_detail(
            "the connection to the provider failed. The provider may still have counted it.".into(),
            &detail,
        ),
        _ => with_detail("the provider returned an error.".into(), &detail),
    };
    Failure {
        reason,
        body,
        provider_message: detail,
    }
}

fn with_detail(sentence: String, detail: &str) -> String {
    if detail.is_empty() {
        sentence
    } else {
        format!("{sentence} Provider message: \"{detail}\".")
    }
}

/// The answer had no image. `diagnostics` are the message's: the provider layer leaves one for
/// each image call that gave none. `text` is what the model said, if anything: it is shown, but
/// it is not the provider's reason. The answer itself finished, so it may have used quota.
pub fn no_image(provider: &str, diagnostics: &[Value], text: &str) -> Failure {
    let calls = || {
        diagnostics
            .iter()
            .rev()
            .filter(|d| d["type"] == "image_generation_call")
    };
    if let Some(call) = calls().find(|d| d["error"].is_object()) {
        let parts: Vec<&str> = ["code", "message"]
            .iter()
            .filter_map(|key| call["error"][*key].as_str())
            .collect();
        let mut failure = from_provider(provider, &parts.join(": "));
        failure.body.push_str(" This may have used quota.");
        return failure;
    }
    let what = match calls().next() {
        Some(call) if call["status"] == "failed" => "the image call failed.",
        Some(_) => "the image call finished with no image data.",
        None => "the answer had no image.",
    };
    let said = clean_provider_text(text);
    let said = if said.is_empty() {
        String::new()
    } else {
        format!(" The model said: \"{said}\".")
    };
    Failure::plain(
        Reason::NoImage,
        format!(
            "{what} The provider gave no reason. Do not guess one.{said} This may have used quota."
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn policy_is_checked_before_login_so_a_403_policy_is_not_auth() {
        assert_eq!(
            classify("403 Forbidden: content policy violation"),
            Reason::Policy
        );
        assert_eq!(classify("403 Forbidden"), Reason::Login);
        assert_eq!(classify("403 insufficient permissions"), Reason::Login);
        assert_eq!(classify("insufficient credits"), Reason::Quota);
        assert_eq!(classify("insufficient_quota"), Reason::Quota);
        assert_eq!(classify("401 invalid_api_key"), Reason::Login);
    }

    #[test]
    fn a_refused_download_is_not_a_refused_login() {
        for message in [
            "image download failed: HTTP 403",
            "image download failed: HTTP 401",
        ] {
            let failure = from_provider("agnes", message);
            assert_eq!(failure.reason, Reason::Error, "{message}");
            assert!(!failure.body.contains("/login"), "{}", failure.body);
        }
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
        assert_eq!(classify("request ID a429b-17"), Reason::Error);
    }

    #[test]
    fn each_class_has_its_sentence() {
        let quota = from_provider("p", "429 rate limit exceeded");
        assert_eq!(quota.reason, Reason::Quota);
        assert_eq!(quota.provider_message, "429 rate limit exceeded");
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
            .starts_with("the provider refused this prompt. Do not send it again or reword it"));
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
    fn no_image_names_the_case_and_never_invites_a_guess() {
        let call = |status: &str| vec![json!({"type": "image_generation_call", "status": status})];
        let body = |diagnostics: &[Value], text: &str| no_image("p", diagnostics, text).body;
        assert_eq!(
            body(&call("failed"), "  "),
            "the image call failed. The provider gave no reason. Do not guess one. This may have used quota."
        );
        assert_eq!(
            body(&call("completed"), ""),
            "the image call finished with no image data. The provider gave no reason. Do not guess one. This may have used quota."
        );
        assert_eq!(
            body(&call("failed"), "It was blocked."),
            "the image call failed. The provider gave no reason. Do not guess one. The model said: \"It was blocked.\". This may have used quota."
        );
        assert_eq!(
            body(&[], "I cannot draw that."),
            "the answer had no image. The provider gave no reason. Do not guess one. The model said: \"I cannot draw that.\". This may have used quota."
        );
        // A diagnostic of another kind is not an image call.
        assert!(body(&[json!({"type": "transport"})], "").starts_with("the answer had no image."));
    }

    #[test]
    fn a_blocked_image_call_is_a_policy_refusal() {
        // A later call without an error does not hide the reason.
        let diagnostics = [
            json!({
                "type": "image_generation_call", "status": "failed",
                "error": {"code": "moderation_blocked", "message": "Rejected by the safety system."},
            }),
            json!({"type": "image_generation_call", "status": "failed"}),
        ];
        let failure = no_image("p", &diagnostics, "I couldn't generate that image.");
        assert_eq!(failure.reason, Reason::Policy);
        assert_eq!(
            failure.body,
            "the provider refused this prompt. Do not send it again or reword it to get around the refusal; tell the user. Provider message: \"moderation_blocked: Rejected by the safety system.\". This may have used quota."
        );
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
