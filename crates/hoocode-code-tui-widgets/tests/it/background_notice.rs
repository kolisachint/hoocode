//! The background-subagent notice: parsing the text the loop hands the
//! transcript, and its outline and peek drawings.
//!
//! The inputs are the loop's real text. `create_default_background_result_message`
//! writes the two-line glance header, the Agent tool writes the body, and
//! the transcript joins the text blocks with no separator, so the header's
//! trailing newline opens the body.

use hoocode_code_tui_widgets::background_notice::{
    parse_background_notice, BackgroundNotice, BackgroundNoticeComponent, NoticeVerdict,
};
use hoocode_tui_render::{Component, FoldHost};
use hoocode_tui_util::visible_width;

use crate::support::{lock, strip};

const CALL_ID: &str = "toolu_01Hx7";

/// The machine line: the raw call id verbatim, the resume label, the
/// pointer to the full result.
fn machine_line(label: &str) -> String {
    format!("  {CALL_ID} · resume_task_id: {label} · full result below\n")
}

/// The loop's glance header for a done run with no target.
fn header(label: &str) -> String {
    format!("› ● {label} · done\n{}", machine_line(label))
}

/// A done notice: the Agent tool's body with the summary, the outstanding
/// count (empty when none are running), and its "Read the full result" line.
fn done_text(summary: &str, tail: &str) -> String {
    format!(
        "{}explore#4 finished ● — {summary}.{tail}\n\
         Read the full result with AgentOutput(\"explore#4\").",
        header("explore#4")
    )
}

/// A done notice that names its target: the glance line carries the
/// description and the short model, and so does the body.
fn described_done_text(summary: &str, tail: &str) -> String {
    format!(
        "› ● explore#4  audit the db layer · done · haiku-5-5\n{}explore#4 (\"audit the db layer\") finished ● — {summary}.{tail}\n\
         Read the full result with AgentOutput(\"explore#4\").\n\
         {MODEL}\n\
         resume_task_id: explore#4",
        machine_line("explore#4")
    )
}

/// A failed dispatch's body: a single line, no "Read the full result".
fn failed_text() -> String {
    format!(
        "› ⊗ explore#1 · failed\n{}explore#1 failed ⊗ — provider timed out after 95s",
        machine_line("explore#1")
    )
}

/// A cancelled run's notice, with its target on both lines.
fn cancelled_text() -> String {
    format!(
        "› ⊗ explore#3  trace it · cancelled\n{}explore#3 (\"trace it\") cancelled ⊗ — cancelled before it started",
        machine_line("explore#3")
    )
}

/// The header old session files carry: the tool and the call id, no label.
/// It still parses (back-compat).
const OLD_HEADER: &str = "Background tool \"Agent\" (id toolu_01Hx7) finished:";

/// The label-first header the previous look wrote: the resume label with
/// the raw call id in parens. It still parses (back-compat).
const PAREN_HEADER: &str = "Background agent explore#4 (toolu_01Hx7) finished:";

const SUMMARY: &str = "Mapped the module and its three callers";
const MODEL: &str = "[model: anthropic/claude-haiku-5-5, effort high]";

fn render(text: &str, expanded: bool) -> Vec<String> {
    render_at(text, expanded, 100)
}

fn render_at(text: &str, expanded: bool, width: u16) -> Vec<String> {
    let _guard = lock();
    let notice = parse_background_notice(text).expect("a background notice");
    let mut component = BackgroundNoticeComponent::with_elapsed(notice, Some("1m27s".into()));
    component.set_expanded(expanded);
    component.render(width).iter().map(|l| strip(l)).collect()
}

#[test]
fn parses_a_done_notice() {
    // The `4 still running.` machine trailer never reaches the summary.
    let notice = parse_background_notice(&done_text(SUMMARY, " 4 still running."));
    assert_eq!(
        notice,
        Some(BackgroundNotice {
            label: "explore#4".into(),
            description: String::new(),
            call_id: Some("toolu_01Hx7".into()),
            verdict: NoticeVerdict::Finished,
            partial: false,
            summary: SUMMARY.into(),
            body: String::new(),
            model: None,
            effort: None,
            already_read: false,
        })
    );
}

#[test]
fn parses_a_failed_notice() {
    let notice = parse_background_notice(&failed_text()).expect("a failed notice");
    assert_eq!(notice.label, "explore#1");
    assert_eq!(notice.verdict, NoticeVerdict::Failed);
    assert_eq!(notice.summary, "provider timed out after 95s");
}

#[test]
fn parses_a_cancelled_notice() {
    let notice = parse_background_notice(&cancelled_text()).expect("a cancelled notice");
    assert_eq!(notice.label, "explore#3");
    assert_eq!(notice.description, "trace it");
    assert_eq!(notice.verdict, NoticeVerdict::Cancelled);
    assert_eq!(notice.summary, "cancelled before it started");
}

#[test]
fn a_trailing_running_count_never_reaches_the_summary() {
    let tailed =
        parse_background_notice(&done_text(SUMMARY, " 4 still running.")).expect("a done notice");
    assert_eq!(tailed.summary, SUMMARY);
    let notice = parse_background_notice(&done_text(SUMMARY, "")).expect("a done notice");
    assert_eq!(notice.summary, SUMMARY);
}

#[test]
fn outline_shows_the_target_and_facts() {
    let lines = render(&described_done_text(SUMMARY, ""), false);
    assert_eq!(
        lines,
        vec![" ● explore#4  audit the db layer · 1m27s · haiku-5-5 ▸"]
    );
    assert!(!lines.join("").contains('▏'));
    assert!(!lines.join("").contains("Read the full result"));
    assert!(!lines.join("").contains("finished ●"));
}

#[test]
fn outline_drops_the_running_count() {
    // The task panel owns live counts: the head never names them.
    let lines = render(&done_text(SUMMARY, " 4 still running."), false);
    assert_eq!(lines, vec![" ● explore#4 · 1m27s ▸"]);
    assert!(!lines.join("").contains("still running"));
}

#[test]
fn narrow_rows_shorten_the_target_and_keep_the_facts() {
    let lines = render_at(&described_done_text(SUMMARY, ""), false, 41);
    assert_eq!(lines, vec![" ● explore#4  audi… · 1m27s · haiku-5-5 ▸"]);
    for line in &lines {
        assert!(visible_width(line) <= 41, "{line:?}");
    }
}

#[test]
fn peek_adds_a_summary_line_with_the_gutter() {
    let lines = render(&done_text(SUMMARY, " 4 still running."), true);
    assert_eq!(
        lines,
        vec![
            " ● explore#4 · 1m27s ▾",
            "    │ Mapped the module and its three callers",
        ]
    );
    assert!(lines[1].starts_with("    │ "));
    assert!(!lines.join("").contains('▏'));
    assert!(!lines.join("").contains("Read the full result"));
}

#[test]
fn peek_adds_the_model_line_when_the_text_has_one() {
    let lines = render(&described_done_text(SUMMARY, " 4 still running."), true);
    assert_eq!(
        lines,
        vec![
            " ● explore#4  audit the db layer · 1m27s · haiku-5-5 ▾",
            "    │ Mapped the module and its three callers",
            "    model haiku-5-5 · effort high",
        ]
    );
    // The marker itself never reaches the drawing, at either density.
    assert!(!lines.join("").contains("[model"));
    assert_eq!(render(&described_done_text(SUMMARY, ""), false).len(), 1);
}

#[test]
fn a_failed_notice_renders_its_reason_at_peek() {
    let lines = render(&failed_text(), true);
    assert_eq!(
        lines,
        vec![
            " ⊗ explore#1 · failed · 1m27s ▾",
            "    │ provider timed out after 95s",
        ]
    );
}

#[test]
fn a_cancelled_notice_reads_all_dim_with_its_word() {
    let lines = render(&cancelled_text(), true);
    assert_eq!(
        lines,
        vec![
            " ⊗ explore#3  trace it · cancelled · 1m27s ▾",
            "    │ cancelled before it started",
        ]
    );
}

#[test]
fn a_partial_notice_marks_the_head() {
    let text = format!(
        "› ● explore#4  audit the db layer · done · haiku-5-5\n{}explore#4 (\"audit the db layer\") finished ● (partial — resume to continue) — {SUMMARY}.\n\
         Read the full result with AgentOutput(\"explore#4\").\n{MODEL}",
        machine_line("explore#4")
    );
    let notice = parse_background_notice(&text).expect("a partial notice");
    assert!(notice.partial);
    assert_eq!(
        render(&text, false),
        vec![" ● explore#4  audit the db layer (partial) · 1m27s · haiku-5-5 ▸"]
    );
}

#[test]
fn text_that_is_not_a_notice_falls_back() {
    // Plain text, an empty string, and the dispatch placeholder.
    assert_eq!(parse_background_notice(""), None);
    assert_eq!(parse_background_notice("hello there"), None);
    assert_eq!(
        parse_background_notice(
            "Started \"Agent\" in the background. Its result will arrive as a follow-up message once it finishes — keep working in the meantime."
        ),
        None
    );
    // A header with a body that carries no `type#n` label.
    assert_eq!(
        parse_background_notice(&format!("{}Mapped the module.", header("explore#4"))),
        None
    );
    // A notice line without the header it always comes after.
    assert_eq!(
        parse_background_notice("explore#4 finished ● — Mapped the module."),
        None
    );
    // A machine line without the resume label it always carries.
    assert_eq!(
        parse_background_notice(&format!(
            "› ● explore#4 · done\n  {CALL_ID} · full result below\nexplore#4 finished ● — Mapped the module."
        )),
        None
    );
}

/// The notice the Agent tool writes since 2026-10-30 names the run's
/// description after its label; it still parses, and keeps the description.
#[test]
fn parses_a_notice_that_names_its_description() {
    let notice = parse_background_notice(&described_done_text(SUMMARY, ""))
        .expect("a notice with a description");
    assert_eq!(notice.label, "explore#4");
    assert_eq!(notice.description, "audit the db layer");
    assert_eq!(notice.verdict, NoticeVerdict::Finished);
    assert_eq!(notice.summary, SUMMARY);
    assert_eq!(notice.call_id.as_deref(), Some("toolu_01Hx7"));
}

/// Old session files carry the tool-and-call-id header with no resume
/// label. It still parses, with the same call id and body.
#[test]
fn parses_the_old_tool_and_call_id_header() {
    let body = "explore#4 finished ● — Mapped the module.\n\
         Read the full result with AgentOutput(\"explore#4\").";
    let new_shape = parse_background_notice(&format!("{}{body}", header("explore#4")))
        .expect("the new header parses");
    let old_shape =
        parse_background_notice(&format!("{OLD_HEADER}{body}")).expect("the old header parses");
    assert_eq!(old_shape.call_id, new_shape.call_id);
    assert_eq!(old_shape.call_id.as_deref(), Some("toolu_01Hx7"));
    assert_eq!(old_shape.label, "explore#4");
    assert_eq!(old_shape.verdict, NoticeVerdict::Finished);
    assert_eq!(old_shape.summary, "Mapped the module");
    let _guard = lock();
    let mut component = BackgroundNoticeComponent::with_elapsed(old_shape, Some("1m27s".into()));
    component.set_expanded(false);
    let lines: Vec<String> = component
        .render(100)
        .iter()
        .map(|l| strip(l).trim_end().to_string())
        .collect();
    assert_eq!(lines, vec![" ● explore#4 · 1m27s ▸"]);
}

/// The previous look's label-first header (`Background agent explore#4
/// (id …) finished:`) still parses, with the same call id and body.
#[test]
fn parses_the_label_first_paren_id_header() {
    let body = "explore#4 finished ● — Mapped the module.\n\
         Read the full result with AgentOutput(\"explore#4\").";
    let new_shape = parse_background_notice(&format!("{}{body}", header("explore#4")))
        .expect("the new header parses");
    let paren_shape =
        parse_background_notice(&format!("{PAREN_HEADER}{body}")).expect("the paren header parses");
    assert_eq!(paren_shape.call_id, new_shape.call_id);
    assert_eq!(paren_shape.call_id.as_deref(), Some("toolu_01Hx7"));
    assert_eq!(paren_shape.label, "explore#4");
    assert_eq!(paren_shape.verdict, NoticeVerdict::Finished);
    assert_eq!(paren_shape.summary, "Mapped the module");
    let _guard = lock();
    let mut component = BackgroundNoticeComponent::with_elapsed(paren_shape, Some("1m27s".into()));
    component.set_expanded(false);
    let lines: Vec<String> = component
        .render(100)
        .iter()
        .map(|l| strip(l).trim_end().to_string())
        .collect();
    assert_eq!(lines, vec![" ● explore#4 · 1m27s ▸"]);
}

/// Sessions saved before 2026-12-13 carry the old marks (`✓` `✗` `⊘`), which
/// still parse to the same verdicts as the shared set's `●` and `⊗`.
#[test]
fn notices_with_the_old_marks_still_parse() {
    let cases = [
        (
            done_text("Mapped it", ""),
            "finished ●",
            "finished ✓",
            NoticeVerdict::Finished,
        ),
        (failed_text(), "failed ⊗", "failed ✗", NoticeVerdict::Failed),
        (
            cancelled_text(),
            "cancelled ⊗",
            "cancelled ⊘",
            NoticeVerdict::Cancelled,
        ),
    ];
    for (text, new, old, verdict) in cases {
        let current = parse_background_notice(&text).expect("current marks parse");
        let saved =
            parse_background_notice(&text.replace(new, old)).expect("old marks still parse");
        assert_eq!(current.verdict, verdict, "{text}");
        assert_eq!(saved, current, "{old}");
    }
}

/// The Agent tool's real body for a done run with its answer in the text
/// (`[model: …]` marker, `resume_task_id` line, blank row, the answer).
fn answered_text(answer: &str) -> String {
    format!(
        "› ● explore#1  Scout perf + tab switcher · done · deepseek-v4.1-flash\n{}\
         explore#1 (\"Scout perf + tab switcher\") finished ● — **Status: complete**.\n\
         [model: opencode-go/deepseek-v4.1-flash, effort high]\n\
         resume_task_id: explore#1\n\n{answer}",
        machine_line("explore#1")
    )
}

/// Collapsed by default: the notice is its one head line, nothing more.
#[test]
fn a_notice_is_collapsed_by_default() {
    let _guard = lock();
    let notice = parse_background_notice(&answered_text("## Summary\n- one")).expect("a notice");
    let mut component = BackgroundNoticeComponent::with_elapsed(notice, Some("5m20s".into()));
    assert!(!component.is_expanded());
    let lines: Vec<String> = component.render(100).iter().map(|l| strip(l)).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines[0].contains('›'), "{lines:?}");
    assert!(!lines[0].contains("full result below"), "{lines:?}");
    assert!(lines[0].contains("explore#1  Scout perf + tab switcher"));
    assert!(lines[0].contains("5m20s · deepseek-v4.1-flash"));
}

/// Opened, the answer draws as Markdown: the heading loses its marks, the
/// list item keeps its bullet and drops its emphasis marks, and the model
/// line follows.
#[test]
fn opened_notice_renders_the_answer_as_markdown() {
    let lines = render(&answered_text("## Summary\n- **one**\n- two"), true);
    assert!(
        lines[0].starts_with(" ● explore#1  Scout perf"),
        "{lines:?}"
    );
    let all = lines.join("\n");
    assert!(!all.contains("##"), "{all}");
    assert!(!all.contains("**"), "{all}");
    assert!(!all.contains("[model"), "{all}");
    assert!(!all.contains("resume_task_id"), "{all}");
    assert!(!all.contains("full result below"), "{all}");
    let summary = lines
        .iter()
        .position(|l| l.contains("Summary"))
        .expect("heading");
    let one = lines
        .iter()
        .position(|l| l.contains("one"))
        .expect("list item");
    assert!(summary > 0 && one > summary, "{lines:?}");
    assert!(lines[one].starts_with("    │ - one"), "{lines:?}");
    assert!(
        lines.iter().any(|l| l.starts_with("    │ - two")),
        "{lines:?}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("    model deepseek-v4.1-flash · effort high"),
        "{lines:?}"
    );
}

/// The body is the answer alone: the head line, the model marker, the pointer
/// lines and the blank row before the answer are all left out.
#[test]
fn body_is_the_answer_without_the_machine_lines() {
    let notice =
        parse_background_notice(&answered_text("## Summary\n- one\n\nTail.\n")).expect("a notice");
    assert_eq!(notice.body, "## Summary\n- one\n\nTail.");
    assert_eq!(notice.summary, "**Status: complete**");
    assert_eq!(notice.model.as_deref(), Some("deepseek-v4.1-flash"));
    assert_eq!(notice.effort.as_deref(), Some("high"));
}

/// The old headers carry the answer after their one line, with the pointer
/// line dropped; a body that is only the "already read" note is empty, so
/// opening the notice falls back to the summary.
#[test]
fn body_drops_the_pointer_lines_and_the_already_read_note() {
    let old = parse_background_notice(&done_text(SUMMARY, "")).expect("an old-style notice");
    assert_eq!(old.body, "");
    let read = parse_background_notice(&format!(
        "› ● explore#1 · done\n{}explore#1 finished ● — Mapped it.\n[model: a/b, effort high]\nresume_task_id: explore#1\n\n(Already read with AgentOutput(\"explore#1\").)",
        machine_line("explore#1")
    ))
    .expect("a notice");
    assert_eq!(read.body, "");
    assert_eq!(read.summary, "Mapped it");
    let lines = render(&format!(
        "› ● explore#1 · done\n{}explore#1 finished ● — Mapped it.\n[model: a/b, effort high]\nresume_task_id: explore#1\n\n(Already read with AgentOutput(\"explore#1\").)",
        machine_line("explore#1")
    ), true);
    assert_eq!(
        lines,
        vec![
            " ● explore#1 · 1m27s · b ▾",
            "    │ Mapped it",
            "    model b · effort high",
        ]
    );
}

/// A failed run that carries the model line and no answer: the body is
/// empty, and opening shows the failure reason, never the machine text.
#[test]
fn a_failed_notice_with_a_retried_model_line_has_no_body() {
    let text = format!(
        "› ⊗ explore#1 · failed\n{}explore#1 failed ⊗ — provider timed out after 95s.\n\
         [model: a/b, effort high] [retried on the session's model]\n\
         resume_task_id: explore#1",
        machine_line("explore#1")
    );
    let notice = parse_background_notice(&text).expect("a failed notice");
    assert_eq!(notice.verdict, NoticeVerdict::Failed);
    assert_eq!(notice.summary, "provider timed out after 95s");
    assert_eq!(notice.body, "");
    assert_eq!(notice.model.as_deref(), Some("b"));
    assert_eq!(notice.effort.as_deref(), Some("high"));
    let lines = render(&text, true);
    assert_eq!(
        lines,
        vec![
            " ⊗ explore#1 · failed · 1m27s · b ▾",
            "    │ provider timed out after 95s",
            "    model b · effort high",
        ]
    );
    assert!(!lines.join("").contains("[retried"));
}

/// The answer is verbatim: a `resume_task_id` line or a `[model: …]` mention
/// inside it stays in the body, and only the machine block's model is read.
#[test]
fn an_answer_keeps_machine_looking_lines_verbatim() {
    let answer = "## Summary\nresume_task_id: explore#2\nSee [model: x] above.\n- one";
    let text = answered_text(answer);
    let notice = parse_background_notice(&text).expect("a notice");
    assert_eq!(notice.body, answer);
    assert_eq!(notice.model.as_deref(), Some("deepseek-v4.1-flash"));
    let lines = render(&text, true);
    let all = lines.join("\n");
    assert!(all.contains("resume_task_id: explore#2"), "{all}");
    assert!(all.contains("[model: x]"), "{all}");
}

/// The copy text is the label, the description and the whole answer.
#[test]
fn copy_text_carries_the_full_answer() {
    let _guard = lock();
    let notice = parse_background_notice(&answered_text("## Summary\n- one")).expect("a notice");
    let component = BackgroundNoticeComponent::with_elapsed(notice, None);
    let id = component.folds()[0].id.clone();
    let text = component.fold_text(&id).expect("copy text");
    assert_eq!(
        text,
        "explore#1 Scout perf + tab switcher\n## Summary\n- one"
    );
}

/// `already_read` is true only for the bare "Already read" note: a note with
/// an answer after it, a failed or a cancelled notice, and a notice that
/// carries its answer are not.
#[test]
fn already_read_is_true_only_for_the_bare_note() {
    let bare = format!(
        "› ● explore#1 · done\n{}explore#1 finished ● — Mapped it.\n[model: a/b, effort high]\nresume_task_id: explore#1\n\n(Already read with AgentOutput(\"explore#1\").)",
        machine_line("explore#1")
    );
    assert!(
        parse_background_notice(&bare)
            .expect("a notice")
            .already_read
    );
    let answered = parse_background_notice(&answered_text("## Summary\n- one")).expect("a notice");
    assert!(!answered.already_read);
    let mixed = parse_background_notice(&answered_text(
        "(Already read with AgentOutput(\"explore#1\").)\nMore.",
    ))
    .expect("a notice");
    assert!(!mixed.already_read);
    assert_eq!(
        mixed.body,
        "(Already read with AgentOutput(\"explore#1\").)\nMore."
    );
    for text in [done_text(SUMMARY, ""), failed_text(), cancelled_text()] {
        let notice = parse_background_notice(&text).expect("a notice");
        assert!(!notice.already_read, "{text}");
    }
}

/// The head sits one column in, under a tool row's mark, and the opened body
/// rows (the gutter's Markdown rows and the model line) start at column 4,
/// the tool block's body column.
#[test]
fn the_head_is_indented_and_the_body_sits_at_column_four() {
    let lines = render(&answered_text("## Summary\n- one"), true);
    assert!(
        lines[0].starts_with(" ● explore#1  Scout perf"),
        "{lines:?}"
    );
    assert!(lines[0].ends_with(" ▾"), "{lines:?}");
    let one = lines
        .iter()
        .position(|l| l.contains("one"))
        .expect("list item");
    assert!(lines[one].starts_with("    │ - one"), "{lines:?}");
    assert_eq!(
        lines.last().map(String::as_str),
        Some("    model deepseek-v4.1-flash · effort high"),
        "{lines:?}"
    );
    let closed = render(&answered_text("## Summary\n- one"), false);
    assert!(closed[0].starts_with(" ● explore#1"), "{closed:?}");
}

/// No row is wider than the width, head, body and the indicator included.
#[test]
fn no_row_is_wider_than_the_width() {
    let long = "A long answer line that runs well past a narrow row and keeps going to wrap";
    let texts = [
        described_done_text(SUMMARY, ""),
        failed_text(),
        cancelled_text(),
        answered_text(&format!("## Summary\n- {long}\n{MODEL}")),
    ];
    for text in &texts {
        for width in [40u16, 120] {
            for expanded in [false, true] {
                let lines = render_at(text, expanded, width);
                for line in &lines {
                    assert!(
                        visible_width(line) <= width as usize,
                        "width {width}: {line:?}"
                    );
                }
            }
            // The indicator still fits on the head at the edge.
            let head = render_at(&described_done_text(SUMMARY, ""), false, width);
            assert!(head[0].trim_end().ends_with('▸'), "{head:?}");
        }
    }
}
