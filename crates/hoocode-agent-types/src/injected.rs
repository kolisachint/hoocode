//! User messages the agent loop injects itself, rather than ones a person typed.
//!
//! A background subagent's result, a finished shell job's wake, a background
//! tool that failed: the loop writes each as a user message so the model sees
//! it, with no one having typed it. The TUI and the app-server both read these
//! back from history, so they share one detector here.

use hoocode_ai_types::Content;

use crate::AgentMessage;

/// The message that wakes an idle agent for finished shell jobs (see
/// `JobNotices::wake_pending` in `hoocode-code-agent-session`). It names no
/// job: the model call it starts appends the notices, marked as not typed by
/// the user.
pub const JOB_WAKE_MESSAGE: &str =
    "[Notice from hoocode, not typed by the user] Background shell job(s) finished.";

/// Set in a background result's details when the model has read it already, with
/// another call. Such a result is kept, but it gives the model nothing to answer.
pub const ALREADY_READ: &str = "alreadyRead";

/// The loop's text for a background tool that settled unexpectedly
/// (`background_result_message` in `hoocode-agent-loop`).
const FAILED_UNEXPECTEDLY: &str = "A background tool failed unexpectedly: ";

/// Whether `text` is a user message the agent loop injected rather than one a
/// person typed. Covers the loop's shapes, written by `hoocode-agent-loop`:
///
/// - the glance header of a background subagent's result or failure:
///   `› ● <label>  <description> · <done|failed|cancelled> · <model>` (or
///   `› ⊗ …`) on line 1, then `  <call_id> · resume_task_id: <label> · full
///   result below`;
/// - the fallback header of a background tool result with no run handle:
///   `Background tool "<name>" (id <id>) finished:` / `failed:`;
/// - the older label-first header still in saved sessions:
///   `Background agent <label> (<id>) finished:` / `failed:`;
/// - a background tool that failed unexpectedly:
///   `A background tool failed unexpectedly: <reason>`;
/// - the shell wake, [`JOB_WAKE_MESSAGE`].
///
/// The headers are anchored at the start, so prose that only mentions them
/// does not match. A false positive remains: typed text that itself starts
/// with an exact loop header (for example a pasted `A background tool failed
/// unexpectedly: …`) is treated as injected. The real fix is a structural
/// marker on the saved message, not more header matching.
pub fn is_injected_message(text: &str) -> bool {
    if text.trim() == JOB_WAKE_MESSAGE {
        return true;
    }
    text.strip_prefix(FAILED_UNEXPECTEDLY).is_some()
        || fallback_header(text)
        || older_agent_header(text)
        || glance_header(text)
}

/// The message a run ended on. A background result that came after the answer,
/// already read by the model, does not stand in for it.
pub fn final_message(messages: &[AgentMessage]) -> Option<&AgentMessage> {
    messages.iter().rev().find(|message| match message {
        AgentMessage::User(user) => !is_injected_message(
            &user
                .content
                .blocks()
                .iter()
                .filter_map(|block| match block {
                    Content::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => true,
    })
}

/// `Background tool "<name>" (id <id>) finished:` / `failed:`, the header a
/// background tool result gets when its body carries no run handle. Returns the
/// tool name and whether it failed. Anchored at the start, so prose that only
/// mentions the words does not match.
pub fn parse_fallback_header(text: &str) -> Option<(&str, bool)> {
    let rest = text.strip_prefix("Background tool \"")?;
    let (name, rest) = rest.split_once("\" (id ")?;
    if name.is_empty() || name.contains('"') {
        return None;
    }
    let (id, rest) = rest.split_once(") ")?;
    if id.is_empty() || id.contains(')') {
        return None;
    }
    if rest.starts_with("finished:") {
        Some((name, false))
    } else if rest.starts_with("failed:") {
        Some((name, true))
    } else {
        None
    }
}

/// How background work that reported ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundVerdict {
    Done,
    Failed,
    Cancelled,
}

/// A background call's result, taken out of the message that brought it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundResult<'a> {
    /// The tool call it answers.
    pub call_id: &'a str,
    pub verdict: BackgroundVerdict,
    /// The result's own text, without the loop's header.
    pub body: &'a str,
}

/// Reads the result of a background call out of the message the loop wrote
/// for it, in any shape that names the call (see [`is_injected_message`]).
pub fn parse_background_result(text: &str) -> Option<BackgroundResult<'_>> {
    if glance_header(text) {
        let (head, rest) = text.split_once('\n')?;
        let (machine, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let (call_id, _) = machine
            .trim_start()
            .split_once(" \u{b7} resume_task_id: ")?;
        let words = head.rsplit(" \u{b7} ");
        let verdict = if head.starts_with("\u{203a} \u{25cf} ") {
            BackgroundVerdict::Done
        } else if words.take(2).any(|word| word.trim() == "cancelled") {
            BackgroundVerdict::Cancelled
        } else {
            BackgroundVerdict::Failed
        };
        return Some(BackgroundResult {
            call_id,
            verdict,
            body,
        });
    }
    let rest = if fallback_header(text) {
        text.split_once("\" (id ")?.1
    } else if older_agent_header(text) {
        text.split_once(" (")?.1
    } else {
        return None;
    };
    let (call_id, rest) = rest.split_once(") ")?;
    let (word, body) = rest.split_once(':')?;
    Some(BackgroundResult {
        call_id,
        verdict: if word == "failed" {
            BackgroundVerdict::Failed
        } else {
            BackgroundVerdict::Done
        },
        body: body.trim_start_matches('\n'),
    })
}

/// What an injected message reports, in one line for a list of messages: the
/// work and how it ended (`Review cart and tax · done`). `None` for a message
/// that a person typed.
pub fn injected_summary(text: &str) -> Option<String> {
    if !is_injected_message(text) {
        return None;
    }
    if text.trim() == JOB_WAKE_MESSAGE {
        return Some("a shell job ended".to_string());
    }
    if let Some(reason) = text.strip_prefix(FAILED_UNEXPECTEDLY) {
        return Some(format!("background work failed: {reason}"));
    }
    if let Some((name, failed)) = parse_fallback_header(text) {
        return Some(format!(
            "{name} \u{b7} {}",
            if failed { "failed" } else { "done" }
        ));
    }
    let head = text.lines().next().unwrap_or_default();
    if glance_header(text) {
        // `› ● <label>  <description> · <done|failed|cancelled> · <model>`
        let rest = head.splitn(3, ' ').nth(2).unwrap_or_default();
        let (label, about) = rest.split_once("  ").unwrap_or((rest, ""));
        let mut parts = about.split(" \u{b7} ").collect::<Vec<_>>();
        let verdict = parts
            .iter()
            .rposition(|word| matches!(word.trim(), "done" | "failed" | "cancelled"));
        parts.truncate(verdict.map_or(parts.len(), |at| at + 1));
        let about = parts.join(" \u{b7} ");
        return Some(match about.trim() {
            "" => label.trim().to_string(),
            about => about.to_string(),
        });
    }
    let label = text.strip_prefix("Background agent ")?.split(' ').next()?;
    let verdict = if head.contains(") failed:") {
        "failed"
    } else {
        "done"
    };
    Some(format!("{label} \u{b7} {verdict}"))
}

fn fallback_header(text: &str) -> bool {
    parse_fallback_header(text).is_some()
}

/// `Background agent <label> (<id>) finished:` / `failed:`, the label-first
/// shape older sessions carry.
fn older_agent_header(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("Background agent ") else {
        return false;
    };
    let Some((label, rest)) = rest.split_once(' ') else {
        return false;
    };
    if label.is_empty() || label.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(rest) = rest.strip_prefix('(') else {
        return false;
    };
    let Some((id, rest)) = rest.split_once(") ") else {
        return false;
    };
    !id.contains(')') && (rest.starts_with("finished:") || rest.starts_with("failed:"))
}

/// The two-line glance header of a background subagent's result or failure,
/// written by `create_default_background_result_message`:
/// `› ● <label>  <description> · <done|failed|cancelled> · <model>` (or
/// `› ⊗ …`) and then `  <call_id> · resume_task_id: <label> · full result
/// below`. The body after it is the result text and is not read.
fn glance_header(text: &str) -> bool {
    let Some(rest) = text
        .strip_prefix("› ● ")
        .or_else(|| text.strip_prefix("› ⊗ "))
    else {
        return false;
    };
    let Some((_, machine)) = rest.split_once('\n') else {
        return false;
    };
    let Some(machine) = machine.strip_prefix("  ") else {
        return false;
    };
    let Some((call_id, rest)) = machine.split_once(" · resume_task_id: ") else {
        return false;
    };
    if call_id.is_empty() || call_id.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((label, _)) = rest.split_once(" · full result below") else {
        return false;
    };
    !label.is_empty() && !label.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLANCE: &str = "› ● explore#4  Audit the db layer · done · haiku-5-5\n  toolu_01Hx7 · resume_task_id: explore#4 · full result below\nexplore#4 (\"Audit the db layer\") finished ● — Mapped it.";

    #[test]
    fn an_injected_message_says_what_it_reports() {
        let glance = "\u{203a} \u{25cf} general-purpose#1  Review cart and tax \u{b7} done \u{b7} muse-ember-1.1\n  call_1|fc_1 \u{b7} resume_task_id: general-purpose#1 \u{b7} full result below\n\nbody";
        let summary = |text: &str| injected_summary(text).unwrap_or_default();
        assert_eq!(summary(glance), "Review cart and tax \u{b7} done");
        assert_eq!(
            summary(
                &glance
                    .replace("\u{25cf}", "\u{2297}")
                    .replace("done", "cancelled")
            ),
            "Review cart and tax \u{b7} cancelled"
        );
        assert_eq!(
            summary("Background agent explore#4 (id-1) failed: no model"),
            "explore#4 \u{b7} failed"
        );
        assert_eq!(
            summary("Background tool \"Image\" (id c1) finished:\nok"),
            "Image \u{b7} done"
        );
        assert_eq!(summary(JOB_WAKE_MESSAGE), "a shell job ended");
        assert_eq!(injected_summary("run the tests"), None);
    }

    #[test]
    fn every_injected_shape_is_recognised() {
        assert!(is_injected_message(GLANCE));
        assert!(is_injected_message(
            "› ⊗ explore#1 · failed\n  toolu_09zz · resume_task_id: explore#1 · full result below\nexplore#1 failed ⊗ — timed out"
        ));
        assert!(is_injected_message(
            "Background tool \"Agent\" (id toolu_01Hx7) finished:\nexplore#4 (\"scan\") finished ● — Mapped it."
        ));
        assert!(is_injected_message(
            "Background agent explore#4 (toolu_01Hx7) finished:\nexplore#4 (\"scan\") finished ● — Mapped it."
        ));
        assert!(is_injected_message(
            "Background tool \"bg\" (id bg-1) failed:boom"
        ));
        assert!(is_injected_message(JOB_WAKE_MESSAGE));
        assert!(is_injected_message(&format!("  {JOB_WAKE_MESSAGE}\n")));
        assert!(is_injected_message(
            "A background tool failed unexpectedly: task panicked"
        ));
    }

    #[test]
    fn the_fallback_header_parses_its_name_and_state() {
        assert_eq!(
            parse_fallback_header("Background tool \"Agent\" (id toolu_01Hx7) finished:\nbody"),
            Some(("Agent", false))
        );
        assert_eq!(
            parse_fallback_header("Background tool \"bg\" (id bg-1) failed:boom"),
            Some(("bg", true))
        );
        assert_eq!(
            parse_fallback_header("Background tool \"Agent\" is cool"),
            None
        );
    }

    #[test]
    fn a_background_result_names_its_call_and_its_end() {
        let result = parse_background_result(GLANCE).expect("a result");
        assert_eq!(result.call_id, "toolu_01Hx7");
        assert_eq!(result.verdict, BackgroundVerdict::Done);
        assert!(result.body.starts_with("explore#4 (\"Audit"));

        let text = "› ⊗ explore#1  Look · cancelled · haiku-5-5\n  toolu_09 · resume_task_id: explore#1 · full result below\nexplore#1 cancelled ⊗";
        let result = parse_background_result(text).expect("a result");
        assert_eq!(result.verdict, BackgroundVerdict::Cancelled);

        let text = "Background tool \"Video\" (id call-7) failed:\nvideo-1 failed: no credit";
        assert_eq!(
            parse_background_result(text),
            Some(BackgroundResult {
                call_id: "call-7",
                verdict: BackgroundVerdict::Failed,
                body: "video-1 failed: no credit",
            })
        );
        assert_eq!(parse_background_result("run the tests"), None);
        assert_eq!(parse_background_result(JOB_WAKE_MESSAGE), None);
    }

    #[test]
    fn typed_text_that_mentions_the_shapes_is_not_injected() {
        assert!(!is_injected_message(
            "Background tool \"Agent\" is cool, so is (id x) finished: yes"
        ));
        assert!(!is_injected_message(
            "Background agent is the word for it, not finished: yet"
        ));
        assert!(!is_injected_message(
            "I saw A background tool failed unexpectedly: before"
        ));
        assert!(!is_injected_message(&format!("{JOB_WAKE_MESSAGE} please")));
        assert!(!is_injected_message(&format!("look at this: {GLANCE}")));
        assert!(!is_injected_message("run the tests"));
        assert!(!is_injected_message(""));
    }
}
