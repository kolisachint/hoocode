//! User messages the agent loop injects itself, rather than ones a person typed.
//!
//! A background subagent's result, a finished shell job's wake, a background
//! tool that failed: the loop writes each as a user message so the model sees
//! it, with no one having typed it. The TUI and the app-server both read these
//! back from history, so they share one detector here.

/// The message that wakes an idle agent for finished shell jobs (see
/// `JobNotices::wake_pending` in `hoocode-code-agent-session`). It names no
/// job: the model call it starts appends the notices, marked as not typed by
/// the user.
pub const JOB_WAKE_MESSAGE: &str =
    "[Notice from hoocode, not typed by the user] Background shell job(s) finished.";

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
