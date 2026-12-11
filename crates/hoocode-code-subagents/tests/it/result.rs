//! subagent-result.test.ts: `buildSubagentResult`, `writeSubagentResult`
//! and `buildTaskForest`.

use hoocode_agent_types::AgentMessage;
use hoocode_ai_types::{AssistantMessage, Content, StopReason, ToolCallContent};
use hoocode_code_subagents::output_verifier::OutputVerifier;
use hoocode_code_subagents::result::*;
use hoocode_code_task_store::{Task, TaskSource, TaskStatus};
use serde_json::json;

fn assistant(content: Vec<Content>, stop_reason: StopReason, error: Option<&str>) -> AgentMessage {
    AgentMessage::Assistant(AssistantMessage {
        content,
        stop_reason,
        error_message: error.map(String::from),
        ..Default::default()
    })
}

fn assistant_text(text: &str) -> AgentMessage {
    assistant(vec![Content::text(text)], StopReason::Stop, None)
}

fn assistant_tool_call(name: &str, args: serde_json::Value) -> AgentMessage {
    assistant(
        vec![Content::ToolCall(ToolCallContent {
            id: "x".into(),
            name: name.into(),
            arguments: args,
            thought_signature: None,
        })],
        StopReason::ToolUse,
        None,
    )
}

fn build(messages: &[AgentMessage]) -> SubagentResultFile {
    build_subagent_result(messages, None, BuildSubagentResultOptions::default())
}

#[test]
fn uses_the_last_assistant_text_as_the_summary() {
    let result = build(&[assistant_text("first"), assistant_text("final answer")]);
    assert_eq!(result.summary, "final answer");
    assert_eq!(result.status, ResultStatus::Complete);
    assert!(result.confidence >= 0.5);
}

#[test]
fn prefixes_a_summary_taken_from_an_earlier_turn() {
    // The final message is tool-only, so the summary is earlier narration.
    let result = build(&[
        assistant_text("Found it at pool.rs:176."),
        assistant_tool_call("Read", json!({"path": "src/pool.rs"})),
    ]);
    assert_eq!(
        result.summary,
        "(from an earlier turn) Found it at pool.rs:176."
    );
}

#[test]
fn no_prefix_when_only_an_empty_aborted_message_follows_the_text() {
    // A deadline wrap-up aborts with no content: the earlier text is the
    // answer, not stale narration.
    let aborted = assistant(
        Vec::new(),
        StopReason::Aborted,
        Some("Request was aborted."),
    );
    let result = build(&[assistant_text("Summary of findings."), aborted]);
    assert_eq!(result.summary, "Summary of findings.");
}

#[test]
fn prefixes_a_summary_when_a_tool_call_follows_an_aborted_wrap_up_text() {
    let result = build(&[
        assistant_text("Found it at pool.rs:176."),
        assistant_tool_call("Read", json!({"path": "src/pool.rs"})),
        assistant(Vec::new(), StopReason::Aborted, None),
    ]);
    assert_eq!(
        result.summary,
        "(from an earlier turn) Found it at pool.rs:176."
    );
}

#[test]
fn no_prefix_when_the_final_message_has_the_text() {
    let result = build(&[
        assistant_text("older"),
        assistant_tool_call("Read", json!({"path": "src/pool.rs"})),
        assistant_text("final answer"),
    ]);
    assert_eq!(result.summary, "final answer");
}

#[test]
fn collects_changed_files_from_edit_write_tool_calls() {
    let result = build(&[
        assistant_tool_call("Edit", json!({"path": "src/a.ts"})),
        assistant_tool_call("Write", json!({"file_path": "src/b.ts"})),
        assistant_tool_call("Read", json!({"path": "src/c.ts"})),
        assistant_text("done"),
    ]);
    let mut files = result.files_changed.clone();
    files.sort();
    assert_eq!(files, vec!["src/a.ts", "src/b.ts"]);
}

#[test]
fn marks_failed_when_the_final_assistant_message_is_an_error() {
    let errored = assistant(vec![], StopReason::Error, Some("boom"));
    let result = build(&[assistant_text("partial"), errored]);
    assert_eq!(result.status, ResultStatus::Failed);
}

#[test]
fn surfaces_the_provider_error_message_in_the_summary_on_failure() {
    let errored = assistant(
        vec![Content::text("partial progress")],
        StopReason::Error,
        Some("Anthropic usage limit reached. Please try again later."),
    );
    let result = build(&[errored]);
    assert_eq!(result.status, ResultStatus::Failed);
    assert!(result.summary.contains("usage limit reached"));
    assert!(result.confidence >= 0.5);
}

#[test]
fn falls_back_to_a_placeholder_summary_without_assistant_text() {
    let result = build(&[assistant_tool_call("Edit", json!({"path": "x.ts"}))]);
    assert!(!result.summary.is_empty());
    assert!(result.confidence >= 0.5);
}

#[test]
fn reports_a_partial_result_when_stopped_at_the_turn_cap() {
    let aborted = assistant(
        vec![Content::text(
            "Found the bug in auth.ts; ran out of turns before fixing it.",
        )],
        StopReason::Aborted,
        None,
    );
    let result = build_subagent_result(
        &[assistant_text("investigating"), aborted],
        None,
        BuildSubagentResultOptions {
            reached_max_turns: true,
            ..Default::default()
        },
    );
    assert_eq!(result.status, ResultStatus::Partial);
    assert!(result.confidence >= 0.5);
    assert!(result.summary.contains("Found the bug"));
}

#[test]
fn yields_a_verifier_passing_partial_result_without_assistant_text() {
    let result = build_subagent_result(
        &[assistant_tool_call("Edit", json!({"path": "x.ts"}))],
        None,
        BuildSubagentResultOptions {
            reached_max_turns: true,
            ..Default::default()
        },
    );
    assert_eq!(result.status, ResultStatus::Partial);
    assert!(!result.summary.is_empty());
    assert!(result.confidence >= 0.5);
}

/// A run cut short by its wall-clock deadline is reported the same way as one
/// cut short by the turn cap: a usable `partial`, not a `failed`.
///
/// The parent kills the process at the deadline, so whatever the subagent wrote
/// before then is all that survives — and if the wrap-up steer landed, that is a
/// real summary rather than nothing. Four of the ten recorded runs in
/// `hoobot/.hoocode/dispatch` died this way with 4-11 finished turns each.
#[test]
fn a_deadline_wrap_up_yields_a_verifier_passing_partial_result() {
    let result = build_subagent_result(
        &[assistant_text("Found the bug at pool.rs:176.")],
        None,
        BuildSubagentResultOptions {
            reached_deadline: true,
            ..Default::default()
        },
    );
    assert_eq!(result.status, ResultStatus::Partial);
    assert!(result.summary.contains("pool.rs:176"));
    assert!(result.confidence >= 0.5);
}

/// With no assistant text at all the summary must still be non-empty and
/// verifier-passing — five of the ten recorded runs never produced one.
#[test]
fn a_deadline_wrap_up_with_no_assistant_text_still_verifies() {
    let result = build_subagent_result(
        &[assistant_tool_call("Edit", json!({"path": "x.ts"}))],
        None,
        BuildSubagentResultOptions {
            reached_deadline: true,
            ..Default::default()
        },
    );
    assert_eq!(result.status, ResultStatus::Partial);
    assert!(!result.summary.is_empty());
    // No final text: the summary names the stop reason, the turn count and the
    // last tool called, instead of a bare "ran out of time".
    assert!(result
        .summary
        .starts_with("No final text. Stop reason: deadline;"));
    assert!(result.summary.contains("last tool: Edit"));
    assert!(result.confidence >= 0.5);
}

/// A stall (SIGUSR1) with no assistant text names `stalled`, not `deadline`:
/// the run did not use up its time.
#[test]
fn a_stall_with_no_assistant_text_names_the_stall_not_the_deadline() {
    let result = build_subagent_result(
        &[assistant_tool_call("Bash", json!({"command": "sleep 99"}))],
        None,
        BuildSubagentResultOptions {
            stalled: true,
            ..Default::default()
        },
    );
    assert_eq!(result.status, ResultStatus::Partial);
    assert!(result
        .summary
        .starts_with("No final text. Stop reason: stalled;"));
    assert!(!result.summary.contains("deadline"));
}

/// A run that finished without any text still gets a verifier-passing summary
/// that says how it stopped.
#[test]
fn a_complete_run_with_no_text_says_why_it_has_no_summary() {
    let result = build(&[assistant_tool_call("Read", json!({"path": "a.rs"}))]);
    assert_eq!(result.status, ResultStatus::Complete);
    assert_eq!(
        result.summary,
        "No final text. Stop reason: tool-use; turns: 1; last tool: Read"
    );
}

/// Without the flag the run is still a clean `complete` — the deadline only
/// changes the verdict when the wrap-up actually fired.
#[test]
fn an_ordinary_run_is_unaffected_by_the_deadline_field() {
    let result = build(&[assistant_text("all good")]);
    assert_eq!(result.status, ResultStatus::Complete);
    assert_eq!(result.confidence, 0.9);
}

#[test]
fn produces_output_that_passes_output_verifier() {
    let cwd = tempfile::tempdir().unwrap();
    let result = build(&[assistant_text("all good")]);
    write_subagent_result(cwd.path(), "task-1", &result);

    let path = cwd
        .path()
        .join(hoocode_code_paths::CONFIG_DIR_NAME)
        .join("dispatch/task-1/result.json");
    let text = std::fs::read_to_string(&path).unwrap();
    // JSON.stringify(result, null, 2)
    assert_eq!(
        text,
        "{\n  \"summary\": \"all good\",\n  \"files_changed\": [],\n  \"confidence\": 0.9,\n  \"status\": \"complete\",\n  \"stop_reason\": \"done\"\n}"
    );
    assert!(OutputVerifier::new(cwd.path()).verify("task-1", None).valid);
}

fn task(id: u64, source: Option<TaskSource>, mode: Option<&str>, parent: Option<u64>) -> Task {
    Task {
        id,
        title: format!("task-{id}"),
        status: TaskStatus::Done,
        source,
        subagent_mode: mode.map(String::from),
        agent: None,
        parent_task_id: parent,
        linked_task_id: None,
        note: None,
        todo_content: None,
        created_at: 0,
        updated_at: 0,
        usage: None,
        key: None,
        next_at: None,
        action: None,
        log_path: None,
    }
}

#[test]
fn forest_nests_children_under_their_parent() {
    let tasks = vec![
        task(1, Some(TaskSource::Subagent), Some("explore"), None),
        task(2, Some(TaskSource::Subagent), Some("review"), Some(1)),
        task(3, Some(TaskSource::Mcp), Some("web"), Some(2)),
    ];
    let forest = build_task_forest(&tasks);
    assert_eq!(forest.len(), 1);
    assert_eq!(forest[0].id, 1);
    assert_eq!(forest[0].subagent_mode.as_deref(), Some("explore"));
    assert_eq!(
        forest[0].children.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![2]
    );
    let grandchild = &forest[0].children[0].children[0];
    assert_eq!(grandchild.id, 3);
    assert_eq!(grandchild.source, Some(TaskSource::Mcp));
    assert_eq!(
        forest[0].to_json()["children"][0]["children"][0],
        json!({"id": 3, "title": "task-3", "status": "done", "source": "mcp",
               "subagentMode": "web", "children": []})
    );
}

#[test]
fn forest_returns_multiple_roots_and_preserves_sibling_order() {
    let tasks = vec![
        task(1, Some(TaskSource::Subagent), None, None),
        task(2, Some(TaskSource::Subagent), None, None),
        task(3, Some(TaskSource::Subagent), None, Some(1)),
        task(4, Some(TaskSource::Subagent), None, Some(1)),
    ];
    let forest = build_task_forest(&tasks);
    assert_eq!(forest.iter().map(|n| n.id).collect::<Vec<_>>(), vec![1, 2]);
    assert_eq!(
        forest[0].children.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![3, 4]
    );
}

/// Every result names why it ended, so the parent (and the ledger) can tell a
/// run that finished from one a limit cut short.
#[test]
fn each_result_names_its_stop_reason() {
    let text = [assistant_text("Done: mapped the module.")];
    let reason = |options: BuildSubagentResultOptions| {
        build_subagent_result(&text, None, options).stop_reason
    };
    assert_eq!(reason(BuildSubagentResultOptions::default()), Some("done"));
    let cases = [
        (
            BuildSubagentResultOptions {
                reached_max_turns: true,
                ..Default::default()
            },
            "turn_limit",
        ),
        (
            BuildSubagentResultOptions {
                reached_deadline: true,
                ..Default::default()
            },
            "time_limit",
        ),
        (
            BuildSubagentResultOptions {
                reached_token_limit: true,
                reached_deadline: true,
                ..Default::default()
            },
            "token_limit",
        ),
        (
            BuildSubagentResultOptions {
                looping: true,
                reached_token_limit: true,
                ..Default::default()
            },
            "looping",
        ),
        (
            BuildSubagentResultOptions {
                stalled: true,
                looping: true,
                ..Default::default()
            },
            "stalled",
        ),
    ];
    for (options, expected) in cases {
        let result = build_subagent_result(&text, None, options);
        assert_eq!(result.status, ResultStatus::Partial, "{expected}");
        assert_eq!(result.stop_reason, Some(expected));
        assert_eq!(result.to_json()["stop_reason"], expected);
    }
}

/// A token-limit or looping stop with no final text names that reason.
#[test]
fn a_token_limit_or_loop_stop_without_text_names_it() {
    let calls = [assistant_tool_call("Read", json!({"path": "a.rs"}))];
    let token = build_subagent_result(
        &calls,
        None,
        BuildSubagentResultOptions {
            reached_token_limit: true,
            ..Default::default()
        },
    );
    assert!(token
        .summary
        .starts_with("No final text. Stop reason: token-limit;"));
    let looping = build_subagent_result(
        &calls,
        None,
        BuildSubagentResultOptions {
            looping: true,
            ..Default::default()
        },
    );
    assert!(looping
        .summary
        .starts_with("No final text. Stop reason: looping;"));
}
