//! The user messages the agent loop injects itself: a background subagent's
//! notice, a finished shell job's wake, a background tool that failed. Each
//! starts a run, but the person did not type it, so it is not a new turn of
//! the task plan (`events.rs` `MessageStart` skips the store's reset for it).

use std::sync::LazyLock;

use hoocode_ai_types::{Content, UserMessage};
use hoocode_code_agent_session::JOB_WAKE_MESSAGE;
use hoocode_code_tui_widgets::injected_row::{InjectedMark, InjectedRowComponent};
use regex::Regex;

/// The loop's text for a background tool that settled unexpectedly
/// (`background_result_message` in `hoocode-agent-loop`).
const FAILED_UNEXPECTEDLY: &str = "A background tool failed unexpectedly: ";

/// The fallback header of a background tool result whose body carries no run
/// handle (`create_default_background_result_message`): `Background tool
/// "<name>" (id <id>) finished:`, or `failed:`. Anchored at the start, so prose
/// that only mentions the words does not match.
static FALLBACK_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^Background tool "([^"]+)" \(id [^)]+\) (finished|failed):"#)
        .expect("fallback header")
});

/// The text of a user message: its text blocks, joined as the transcript reads them.
pub(super) fn user_text(user: &UserMessage) -> String {
    user.content
        .blocks()
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect()
}

/// The one-row stand-in for a message the loop injected, for the three shapes
/// that draw no notice: the shell wake, the fallback header (`finished` or
/// `failed`, with the tool's name) and the unexpected failure (its first line).
/// `None` for any other text. Shared by the check that keeps a plan and the
/// transcript row, so the two cannot disagree.
pub(super) fn injected_row(text: &str) -> Option<InjectedRowComponent> {
    if text.trim() == JOB_WAKE_MESSAGE {
        return Some(InjectedRowComponent::new(
            InjectedMark::Finished,
            "shell jobs finished",
        ));
    }
    if let Some(caps) = FALLBACK_HEADER.captures(text) {
        let mark = match &caps[2] {
            "failed" => InjectedMark::Failed,
            _ => InjectedMark::Finished,
        };
        return Some(InjectedRowComponent::new(
            mark,
            format!("{} {}", &caps[1], &caps[2]),
        ));
    }
    text.strip_prefix(FAILED_UNEXPECTEDLY).map(|reason| {
        let first = reason.lines().next().unwrap_or("").trim();
        let label = format!("background tool failed: {first}");
        InjectedRowComponent::new(InjectedMark::Failed, label.trim_end())
    })
}

/// Whether a user message's text is one the loop injected rather than typed.
/// The detector is shared with the app-server (`hoocode-agent-types`).
pub(super) fn is_injected_notice(text: &str) -> bool {
    hoocode_agent_types::is_injected_message(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_code_tui_widgets::background_notice::parse_background_notice;

    const GLANCE: &str = "› ● explore#4  Audit the db layer · done · haiku-5-5\n  toolu_01Hx7 · resume_task_id: explore#4 · full result below\nexplore#4 (\"Audit the db layer\") finished ● — Mapped it.\n[model: anthropic/claude-haiku-5-5, effort high]\nresume_task_id: explore#4\n\n## Summary\n- one";

    #[test]
    fn the_loops_own_notices_are_injected() {
        // The glance header with its body.
        assert!(is_injected_notice(GLANCE));
        // The older label-first and tool-and-id headers, with a parseable body.
        assert!(is_injected_notice(
            "Background agent explore#4 (toolu_01Hx7) finished:\nexplore#4 (\"scan\") finished ● — Mapped it."
        ));
        assert!(is_injected_notice(
            "Background tool \"Agent\" (id toolu_01Hx7) finished:\nexplore#4 (\"scan\") finished ● — Mapped it."
        ));
        // The fallback header with a body that does not parse, failed or finished.
        assert!(is_injected_notice(
            "Background tool \"bg\" (id bg-1) finished:bg-result: hello"
        ));
        assert!(is_injected_notice(
            "Background tool \"bg\" (id call_01a2|fc_01a2) failed:boom"
        ));
        // The shell wake, exact and with surrounding whitespace.
        assert!(is_injected_notice(JOB_WAKE_MESSAGE));
        assert!(is_injected_notice(&format!("  {JOB_WAKE_MESSAGE}\n")));
        // The unexpected failure.
        assert!(is_injected_notice(
            "A background tool failed unexpectedly: task panicked"
        ));
    }

    #[test]
    fn typed_text_is_not_injected() {
        // Prose that only names the shapes.
        assert!(!is_injected_notice("Background tool \"Agent\" is cool"));
        assert!(!is_injected_notice(
            "Background tool \"Agent\" is cool, so is (id x) finished: yes"
        ));
        assert!(!is_injected_notice(
            "Background agent is the word for it, not finished: yet"
        ));
        assert!(!is_injected_notice(
            "I saw A background tool failed unexpectedly: before"
        ));
        // The shell wake's words, typed with more text.
        assert!(!is_injected_notice(&format!("{JOB_WAKE_MESSAGE} please")));
        // A glance header the person quotes after their own words.
        assert!(!is_injected_notice(&format!("look at this: {GLANCE}")));
        // Plain prompts and the empty string.
        assert!(!is_injected_notice("run the tests"));
        assert!(!is_injected_notice(""));
    }

    #[test]
    fn the_detector_covers_every_shape_the_transcript_recognises() {
        // Each sample the row or the notice parser accepts must also be one the
        // shared detector reports as injected.
        let injected = [
            GLANCE.to_string(),
            "› ⊗ explore#1 · failed\n  toolu_09zz · resume_task_id: explore#1 · full result below\nexplore#1 failed ⊗ — timed out".to_string(),
            "Background agent explore#4 (toolu_01Hx7) finished:\nexplore#4 (\"scan\") finished ● — Mapped it.".to_string(),
            "Background agent explore#4 (toolu_01Hx7) failed:\nexplore#4 (\"scan\") failed ⊗ — boom".to_string(),
            "Background tool \"Agent\" (id toolu_01Hx7) finished:\nexplore#4 (\"scan\") finished ● — Mapped it.".to_string(),
            "Background tool \"Agent\" (id toolu_01Hx7) failed:\nexplore#4 (\"scan\") failed ⊗ — boom".to_string(),
            "Background tool \"bg\" (id bg-1) finished:bg-result: hello".to_string(),
            "Background tool \"bg\" (id call_01a2|fc_01a2) failed:boom".to_string(),
            JOB_WAKE_MESSAGE.to_string(),
            format!("  {JOB_WAKE_MESSAGE}\n"),
            "A background tool failed unexpectedly: task panicked\nat frame 2".to_string(),
        ];
        for text in &injected {
            let drawn = injected_row(text).is_some();
            let notice = parse_background_notice(text).is_some();
            assert!(drawn || notice, "neither reader accepts: {text}");
            assert!(
                hoocode_agent_types::is_injected_message(text),
                "the detector misses a shape the transcript recognises: {text}"
            );
        }
        // Typed text is neither drawn nor parsed, and never reported injected.
        let typed = [
            "Background tool \"Agent\" is cool".to_string(),
            "Background tool \"Agent\" is cool, so is (id x) finished: yes".to_string(),
            "Background agent is the word for it, not finished: yet".to_string(),
            "I saw A background tool failed unexpectedly: before".to_string(),
            format!("{JOB_WAKE_MESSAGE} please"),
            format!("look at this: {GLANCE}"),
            "run the tests".to_string(),
            String::new(),
        ];
        for text in &typed {
            assert!(injected_row(text).is_none(), "drawn as injected: {text}");
            assert!(
                parse_background_notice(text).is_none(),
                "parsed as a notice: {text}"
            );
            assert!(
                !hoocode_agent_types::is_injected_message(text),
                "reported injected: {text}"
            );
        }
    }

    #[test]
    fn each_injected_shape_draws_one_row_naming_its_tool_and_state() {
        use hoocode_tui_render::Component;

        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let shapes = [
            (JOB_WAKE_MESSAGE, " ● shell jobs finished"),
            (
                "Background tool \"Agent\" (id x) finished:bg-result: done",
                " ● Agent finished",
            ),
            (
                "Background tool \"Agent\" (id x|fc_1) failed:boom",
                " ⊗ Agent failed",
            ),
            (
                "A background tool failed unexpectedly: task panicked\nat frame 2",
                " ⊗ background tool failed: task panicked",
            ),
        ];
        for (text, want) in shapes {
            let mut row = injected_row(text).expect("an injected row");
            let drawn = row.render(80);
            assert_eq!(
                hoocode_tui_util::strip_vt_control_characters(&drawn.join("\n")),
                want
            );
        }
        // A notice that parses, and typed text, draw no row of this kind.
        assert!(injected_row(GLANCE).is_none());
        assert!(injected_row("run the tests").is_none());
    }
}
