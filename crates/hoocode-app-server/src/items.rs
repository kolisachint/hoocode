//! hoocode messages and tool calls → Codex thread items. Pure functions.

use std::borrow::Cow;

use hoocode_agent_types::{is_injected_message, AgentMessage, AgentToolResult, ToolOrigin};
use hoocode_ai_types::{Content, UserContent};
use hoocode_app_server_protocol::{
    DynamicToolCallStatus, FileUpdateChange, ItemStatus, PatchChangeKind, ResultFileKind, RunState,
    ThreadItem, Turn, TurnPlanStep, TurnPlanStepStatus, TurnStatus, UserInput,
};
use hoocode_code_tools_optin::{TodoStatus, TODO_WRITE_TOOL_NAME};
use serde_json::{json, Value};

/// How a tool call shows up in the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Command,
    FileChange,
    Dynamic,
}

///
/// A plugin or MCP tool is a dynamic call whatever its name: a plugin tool named `Shell` is not
/// the built-in command (`docs/design/plugins.md`, Naming and identity). Only a built-in, or a
/// call with no known origin, takes its kind from the name.
pub fn tool_kind(tool_name: &str, origin: Option<&ToolOrigin>) -> ToolKind {
    if matches!(
        origin,
        Some(ToolOrigin::Plugin { .. } | ToolOrigin::Mcp { .. } | ToolOrigin::Client { .. })
    ) {
        return ToolKind::Dynamic;
    }
    match tool_name {
        "Shell" => ToolKind::Command,
        "Edit" | "Write" => ToolKind::FileChange,
        _ => ToolKind::Dynamic,
    }
}

/// Text of a list of content blocks (text blocks only).
pub fn content_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// What the host knows about a tool call besides its name and arguments: its origin and its
/// renderer hint. Both are written on the item only when present.
#[derive(Debug, Clone, Copy, Default)]
pub struct ToolMeta<'a> {
    pub origin: Option<&'a ToolOrigin>,
    pub render: Option<&'a str>,
}

/// The item a tool call starts as (status `inProgress`).
pub fn tool_item_started(
    id: &str,
    tool_name: &str,
    args: &Value,
    cwd: &str,
    meta: ToolMeta<'_>,
) -> ThreadItem {
    tool_item(id, tool_name, args, cwd, None, meta)
}

/// The finished state of a tool item.
pub enum ToolOutcome<'a> {
    Done {
        result: &'a AgentToolResult,
        is_error: bool,
    },
    Declined,
}

pub fn tool_item_completed(
    id: &str,
    tool_name: &str,
    args: &Value,
    cwd: &str,
    outcome: ToolOutcome<'_>,
    meta: ToolMeta<'_>,
) -> ThreadItem {
    tool_item(id, tool_name, args, cwd, Some(outcome), meta)
}

fn tool_item(
    id: &str,
    tool_name: &str,
    args: &Value,
    cwd: &str,
    outcome: Option<ToolOutcome<'_>>,
    meta: ToolMeta<'_>,
) -> ThreadItem {
    let origin = meta.origin.and_then(|o| serde_json::to_value(o).ok());
    let render = meta.render.map(str::to_string);
    let status = match &outcome {
        None => ItemStatus::InProgress,
        Some(ToolOutcome::Declined) => ItemStatus::Declined,
        Some(ToolOutcome::Done { is_error: true, .. }) => ItemStatus::Failed,
        Some(ToolOutcome::Done { .. }) => ItemStatus::Completed,
    };
    let state = Some(RunState::of_item(status));
    let result = match &outcome {
        Some(ToolOutcome::Done { result, .. }) => Some(*result),
        _ => None,
    };
    match tool_kind(tool_name, meta.origin) {
        ToolKind::Command => ThreadItem::CommandExecution {
            id: id.into(),
            command: args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            cwd: cwd.into(),
            source: "agent".into(),
            status,
            state,
            command_actions: vec![],
            aggregated_output: result.map(|r| content_text(&r.content)),
            exit_code: result.and_then(exit_code),
            duration_ms: None,
            origin: origin.clone(),
            render: render.clone(),
        },
        ToolKind::FileChange => ThreadItem::FileChange {
            id: id.into(),
            changes: vec![file_change(tool_name, args, cwd, result)],
            status,
            state,
            origin: origin.clone(),
            render: render.clone(),
        },
        ToolKind::Dynamic => ThreadItem::DynamicToolCall {
            id: id.into(),
            tool: tool_name.into(),
            arguments: args.clone(),
            status: match status {
                ItemStatus::InProgress => DynamicToolCallStatus::InProgress,
                ItemStatus::Completed => DynamicToolCallStatus::Completed,
                ItemStatus::Failed | ItemStatus::Declined => DynamicToolCallStatus::Failed,
            },
            state,
            success: outcome.as_ref().map(|o| {
                matches!(
                    o,
                    ToolOutcome::Done {
                        is_error: false,
                        ..
                    }
                )
            }),
            content_items: result
                .map(|r| vec![json!({"type": "inputText", "text": content_text(&r.content)})]),
            duration_ms: None,
            origin,
            render,
        },
    }
}

fn exit_code(result: &AgentToolResult) -> Option<i32> {
    result
        .details
        .get("exitCode")
        .and_then(Value::as_i64)
        .map(|c| c as i32)
}

fn file_change(
    tool_name: &str,
    args: &Value,
    cwd: &str,
    result: Option<&AgentToolResult>,
) -> FileUpdateChange {
    let path = absolute(
        &hoocode_code_permissions::mutation_path(args).unwrap_or_default(),
        cwd,
    );
    let diff = result
        .and_then(|r| r.details.get("diff"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            (tool_name == "Write").then(|| {
                args.get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            })
        })
        .unwrap_or_default();
    let kind = if tool_name == "Write" {
        PatchChangeKind::Add
    } else {
        PatchChangeKind::Update { move_path: None }
    };
    FileUpdateChange { path, kind, diff }
}

/// `raw` against `cwd` (empty and absolute paths stay as they are).
fn absolute(raw: &str, cwd: &str) -> String {
    if raw.is_empty() || std::path::Path::new(raw).is_absolute() {
        raw.to_string()
    } else {
        std::path::Path::new(cwd)
            .join(raw)
            .to_string_lossy()
            .into_owned()
    }
}

/// User input → hoocode prompt text and image URLs (data URLs stay as they are).
pub fn input_text(input: &[UserInput]) -> String {
    input
        .iter()
        .filter_map(|i| match i {
            UserInput::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The user's prompt as a protocol item.
pub fn user_message_item(id: &str, content: &UserContent) -> ThreadItem {
    let text = match content {
        UserContent::Text(t) => t.clone(),
        UserContent::Blocks(blocks) => content_text(blocks),
    };
    ThreadItem::UserMessage {
        id: id.into(),
        content: vec![UserInput::Text { text }],
    }
}

/// The text of a user message: its text blocks, joined as the transcript reads them.
fn user_text(user: &hoocode_ai_types::UserMessage) -> Cow<'_, str> {
    match &user.content {
        UserContent::Text(text) => Cow::Borrowed(text.as_str()),
        UserContent::Blocks(blocks) => Cow::Owned(content_text(blocks)),
    }
}

/// Tracks whether a rebuilt turn is open as a saved session is scanned, so the
/// four functions below cannot disagree on where a turn starts.
#[derive(Default)]
struct TurnTracker {
    open: bool,
}

impl TurnTracker {
    /// Whether `m` starts a turn: a message the person typed always does; a
    /// message the agent loop injected itself (a background result, a shell
    /// wake, a failure) starts one only when no turn is open (a session that
    /// begins with a notice, or a wake after the previous reply). Also updates
    /// the open state: a turn opens with its starting message, tool use keeps
    /// it open, and an assistant's final reply closes it.
    fn starts_turn(&mut self, m: &AgentMessage) -> bool {
        match m {
            AgentMessage::User(user) => {
                let starts = !is_injected_message(&user_text(user)) || !self.open;
                if starts {
                    self.open = true;
                }
                starts
            }
            AgentMessage::Assistant(assistant) => {
                if self.open {
                    self.open =
                        matches!(assistant.stop_reason, hoocode_ai_types::StopReason::ToolUse);
                }
                false
            }
            _ => false,
        }
    }
}

/// Rebuild turns from a saved session's messages. A turn starts at each user
/// message the person typed, and at an injected message when no turn is open;
/// item ids are derived from positions so they are stable across reads. A
/// message the agent loop injected is not an item (no protocol item represents
/// it): it only opens its turn and stays in it.
pub fn turns_from_messages(messages: &[AgentMessage], cwd: &str) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    let mut tracker = TurnTracker::default();
    let mut pending_tools: Vec<(String, String, Value, usize)> = Vec::new();
    // Files the current turn wrote, for its `resultFile` items.
    let mut written: Vec<String> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if tracker.starts_turn(message) {
            let AgentMessage::User(user) = message else {
                continue;
            };
            if let Some(turn) = turns.last_mut() {
                let files = result_file_items(&turn.id, &std::mem::take(&mut written));
                turn.items.extend(files);
            }
            let turn_id = rebuilt_turn_id(index);
            let items = if is_injected_message(&user_text(user)) {
                Vec::new()
            } else {
                vec![user_message_item(&format!("{turn_id}-user"), &user.content)]
            };
            turns.push(Turn {
                id: turn_id,
                items,
                status: TurnStatus::Completed,
                error: None,
                started_at: Some(user.timestamp / 1000),
                completed_at: None,
                duration_ms: None,
            });
            pending_tools.clear();
            continue;
        }
        match message {
            AgentMessage::Assistant(assistant) => {
                let Some(turn) = turns.last_mut() else {
                    continue;
                };
                let mut thinking = Vec::new();
                let mut text = String::new();
                for block in &assistant.content {
                    match block {
                        Content::Thinking(t) => thinking.push(t.thinking.clone()),
                        Content::Text(t) => text.push_str(&t.text),
                        Content::ToolCall(call) => {
                            let item = tool_item_started(
                                &call.id,
                                &call.name,
                                &call.arguments,
                                cwd,
                                ToolMeta::default(),
                            );
                            pending_tools.push((
                                call.id.clone(),
                                call.name.clone(),
                                call.arguments.clone(),
                                turn.items.len(),
                            ));
                            turn.items.push(item);
                        }
                        _ => {}
                    }
                }
                if !thinking.is_empty() {
                    turn.items.push(ThreadItem::Reasoning {
                        id: format!("msg-{index}-reasoning"),
                        summary: vec![],
                        content: thinking,
                    });
                }
                if !text.is_empty() {
                    turn.items.push(ThreadItem::AgentMessage {
                        id: format!("msg-{index}"),
                        text,
                    });
                }
                if let Some(error) = &assistant.error_message {
                    turn.error = Some(hoocode_app_server_protocol::TurnError {
                        message: error.clone(),
                        additional_details: None,
                    });
                }
                turn.status = match assistant.stop_reason {
                    hoocode_ai_types::StopReason::Error => TurnStatus::Failed,
                    hoocode_ai_types::StopReason::Aborted => TurnStatus::Interrupted,
                    _ => TurnStatus::Completed,
                };
                turn.completed_at = Some(assistant.timestamp / 1000);
            }
            AgentMessage::ToolResult(tool_result) => {
                let Some(turn) = turns.last_mut() else {
                    continue;
                };
                let Some(pos) = pending_tools
                    .iter()
                    .position(|(id, ..)| *id == tool_result.tool_call_id)
                else {
                    continue;
                };
                let (id, name, args, slot) = pending_tools.remove(pos);
                if !tool_result.is_error {
                    if let Some(path) = written_path(&name, None, &args, cwd) {
                        note_written(&mut written, path);
                    }
                }
                let result = AgentToolResult {
                    content: tool_result.content.clone(),
                    details: tool_result.details.clone().unwrap_or(Value::Null),
                    terminate: false,
                };
                turn.items[slot] = tool_item_completed(
                    &id,
                    &name,
                    &args,
                    cwd,
                    ToolOutcome::Done {
                        result: &result,
                        is_error: tool_result.is_error,
                    },
                    ToolMeta::default(),
                );
            }
            _ => {}
        }
    }
    if let Some(turn) = turns.last_mut() {
        let files = result_file_items(&turn.id, &written);
        turn.items.extend(files);
    }
    turns
}

/// The id [`turns_from_messages`] gives the turn that starts at the user message at `index`.
fn rebuilt_turn_id(index: usize) -> String {
    format!("turn-{index}")
}

/// The id of the last turn [`turns_from_messages`] rebuilds (`None`: no turn yet).
pub fn last_turn_id(messages: &[AgentMessage]) -> Option<String> {
    let mut tracker = TurnTracker::default();
    let mut last = None;
    for (index, message) in messages.iter().enumerate() {
        if tracker.starts_turn(message) {
            last = Some(rebuilt_turn_id(index));
        }
    }
    last
}

/// How many turns' plans a `thread/resume` replays: the most recent ones.
pub const KEPT_PLANS: usize = 20;

/// Each turn's last plan, rebuilt from a saved session: one entry per turn with a successful
/// `TodoWrite`, oldest first, keyed by the turn id [`turns_from_messages`] gives. A later
/// `TodoWrite` in the same turn replaces that turn's plan. The saved session keeps no tool
/// origin, so every saved `TodoWrite` counts as the built-in one, as in the rebuilt items.
pub fn plans_from_messages(messages: &[AgentMessage]) -> Vec<(String, Vec<TurnPlanStep>)> {
    let mut plans: Vec<(String, Vec<TurnPlanStep>)> = Vec::new();
    let mut tracker = TurnTracker::default();
    let mut turn_id: Option<String> = None;
    // TodoWrite call id → its arguments, for its result.
    let mut calls: Vec<(String, Value)> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if tracker.starts_turn(message) {
            turn_id = Some(rebuilt_turn_id(index));
            calls.clear();
            continue;
        }
        match message {
            AgentMessage::Assistant(assistant) if turn_id.is_some() => {
                for block in &assistant.content {
                    if let Content::ToolCall(call) = block {
                        if call.name == TODO_WRITE_TOOL_NAME {
                            calls.push((call.id.clone(), call.arguments.clone()));
                        }
                    }
                }
            }
            AgentMessage::ToolResult(result) if !result.is_error => {
                let (Some(turn), Some(pos)) = (
                    turn_id.as_ref(),
                    calls.iter().position(|(id, _)| *id == result.tool_call_id),
                ) else {
                    continue;
                };
                let (_, args) = calls.remove(pos);
                let Some(plan) = plan_of(TODO_WRITE_TOOL_NAME, None, &args) else {
                    continue;
                };
                match plans.last_mut() {
                    Some((id, last)) if id == turn => *last = plan,
                    _ => plans.push((turn.clone(), plan)),
                }
            }
            _ => {}
        }
    }
    plans
}

/// The last turn's status, read from the end of a saved session (`None`: no turn yet). A turn
/// with no assistant reply after its start was cut off, so it reads `inProgress`; on an idle
/// thread [`RunState::of_thread`] calls that `stopped`. An injected wake message starts such a
/// turn when the reply before it closed the previous one.
pub fn last_turn_status(messages: &[AgentMessage]) -> Option<TurnStatus> {
    let mut tracker = TurnTracker::default();
    let mut start = None;
    for (index, message) in messages.iter().enumerate() {
        if tracker.starts_turn(message) {
            start = Some(index);
        }
    }
    let start = start?;
    let last_reply = messages[start..].iter().rev().find_map(|m| match m {
        AgentMessage::Assistant(a) => Some(a.stop_reason),
        _ => None,
    });
    Some(match last_reply {
        None => TurnStatus::InProgress,
        Some(hoocode_ai_types::StopReason::Error) => TurnStatus::Failed,
        Some(hoocode_ai_types::StopReason::Aborted) => TurnStatus::Interrupted,
        Some(_) => TurnStatus::Completed,
    })
}

/// The first user message's text, for previews.
pub fn preview(messages: &[AgentMessage]) -> String {
    messages
        .iter()
        .find_map(|m| match m {
            AgentMessage::User(u) => Some(match &u.content {
                UserContent::Text(t) => t.clone(),
                UserContent::Blocks(b) => content_text(b),
            }),
            _ => None,
        })
        .unwrap_or_default()
}

/// The plan a built-in `TodoWrite` call sets, as `turn/plan/updated` steps: each item's text
/// and status, in order. `None` for any other tool (a plugin or MCP tool named `TodoWrite`
/// included) and for arguments TodoWrite itself rejects.
pub fn plan_of(
    tool_name: &str,
    origin: Option<&ToolOrigin>,
    args: &Value,
) -> Option<Vec<TurnPlanStep>> {
    if tool_name != TODO_WRITE_TOOL_NAME || !built_in(origin) {
        return None;
    }
    let items = hoocode_code_tools_optin::parse_todo_items(args).ok()?;
    Some(
        items
            .into_iter()
            .map(|item| TurnPlanStep {
                step: item.content.trim().to_string(),
                status: match item.status {
                    TodoStatus::Pending => TurnPlanStepStatus::Pending,
                    TodoStatus::InProgress => TurnPlanStepStatus::InProgress,
                    TodoStatus::Completed => TurnPlanStepStatus::Completed,
                },
            })
            .collect(),
    )
}

fn built_in(origin: Option<&ToolOrigin>) -> bool {
    matches!(origin, None | Some(ToolOrigin::BuiltIn))
}

/// The absolute path a built-in `Write` or `Edit` call changes. `None` for other tools, for a
/// plugin or MCP tool with one of those names, and for a call with no path.
pub fn written_path(
    tool_name: &str,
    origin: Option<&ToolOrigin>,
    args: &Value,
    cwd: &str,
) -> Option<String> {
    if tool_kind(tool_name, origin) != ToolKind::FileChange {
        return None;
    }
    let raw = hoocode_code_permissions::mutation_path(args)?;
    Some(absolute(&raw, cwd))
}

/// Add `path` to a turn's written files, once, keeping the order of first writes.
pub fn note_written(written: &mut Vec<String>, path: String) {
    if !written.contains(&path) {
        written.push(path);
    }
}

/// A turn's `resultFile` items: one per written file that still exists, in order. Ids are
/// `{turn_id}-file-{n}`, so a rebuilt turn gives the same ids.
pub fn result_file_items(turn_id: &str, written: &[String]) -> Vec<ThreadItem> {
    written
        .iter()
        .filter(|path| std::path::Path::new(path).is_file())
        .enumerate()
        .map(|(n, path)| {
            let kind = result_kind(path);
            ThreadItem::ResultFile {
                id: format!("{turn_id}-file-{n}"),
                path: path.clone(),
                kind,
                title: result_title(path, kind),
            }
        })
        .collect()
}

/// A file's kind from its extension (any case).
pub fn result_kind(path: &str) -> ResultFileKind {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" | "mdown" | "mkd" | "mdx" => ResultFileKind::Markdown,
        "html" | "htm" | "xhtml" => ResultFileKind::Html,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "tif" | "tiff"
        | "avif" | "heic" => ResultFileKind::Image,
        "pdf" => ResultFileKind::Pdf,
        "rs" | "py" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "go" | "java" | "kt"
        | "kts" | "swift" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "cs" | "rb" | "php"
        | "sh" | "bash" | "zsh" | "fish" | "ps1" | "lua" | "sql" | "scala" | "dart" | "zig"
        | "hs" | "ml" | "ex" | "exs" | "erl" | "clj" | "r" | "m" | "mm" | "vue" | "svelte"
        | "css" | "scss" | "sass" | "less" | "json" | "jsonc" | "yaml" | "yml" | "toml" | "xml"
        | "gradle" | "cmake" | "nix" | "proto" | "graphql" | "wit" => ResultFileKind::Code,
        _ => ResultFileKind::Other,
    }
}

/// How much of a Markdown file is read to find its title.
const TITLE_SCAN_BYTES: u64 = 64 * 1024;

/// A result file's title: the first Markdown heading of a `markdown` file, else the file name.
pub fn result_title(path: &str, kind: ResultFileKind) -> String {
    let name = || {
        std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string())
    };
    if kind != ResultFileKind::Markdown {
        return name();
    }
    let mut text = String::new();
    let read = std::fs::File::open(path).and_then(|f| {
        use std::io::Read;
        let mut bytes = Vec::new();
        f.take(TITLE_SCAN_BYTES).read_to_end(&mut bytes)?;
        text = String::from_utf8_lossy(&bytes).into_owned();
        Ok(())
    });
    read.ok()
        .and_then(|()| markdown_heading(&text))
        .unwrap_or_else(name)
}

/// The text of the first ATX heading (`#` to `######`) outside code fences and front matter.
pub fn markdown_heading(text: &str) -> Option<String> {
    let mut lines = text.lines().peekable();
    if lines.peek().map(|l| l.trim_end()) == Some("---") {
        lines.next();
        for line in lines.by_ref() {
            if matches!(line.trim_end(), "---" | "...") {
                break;
            }
        }
    }
    let mut fence: Option<&str> = None;
    for line in lines {
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent > 3 {
            continue;
        }
        let trimmed = line.trim_start();
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        let rest = &trimmed[hashes..];
        if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
            continue;
        }
        let title = rest.trim().trim_end_matches('#').trim_end();
        if !title.is_empty() {
            return Some(title.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_ai_types::{AssistantMessage, ToolCallContent, ToolResultMessage, UserMessage};

    fn user(text: &str) -> AgentMessage {
        AgentMessage::User(UserMessage {
            content: UserContent::Text(text.into()),
            timestamp: 1_000,
        })
    }

    #[test]
    fn bash_maps_to_command_execution() {
        let args = json!({"command": "ls -la"});
        let started = tool_item_started("c1", "Shell", &args, "/w", ToolMeta::default());
        assert!(matches!(
            &started,
            ThreadItem::CommandExecution { command, status: ItemStatus::InProgress, .. } if command == "ls -la"
        ));
        let result = AgentToolResult {
            content: vec![Content::text("a\nb")],
            details: json!({}),
            terminate: false,
        };
        let done = tool_item_completed(
            "c1",
            "Shell",
            &args,
            "/w",
            ToolOutcome::Done {
                result: &result,
                is_error: false,
            },
            ToolMeta::default(),
        );
        assert!(matches!(
            done,
            ThreadItem::CommandExecution { status: ItemStatus::Completed, aggregated_output: Some(ref o), .. } if o == "a\nb"
        ));
        let declined = tool_item_completed(
            "c1",
            "Shell",
            &args,
            "/w",
            ToolOutcome::Declined,
            ToolMeta::default(),
        );
        assert!(matches!(
            declined,
            ThreadItem::CommandExecution {
                status: ItemStatus::Declined,
                ..
            }
        ));
    }

    #[test]
    fn edit_maps_to_file_change_with_absolute_path() {
        let item = tool_item_started(
            "e",
            "Edit",
            &json!({"path": "src/a.rs"}),
            "/w",
            ToolMeta::default(),
        );
        let ThreadItem::FileChange { changes, .. } = item else {
            panic!("not a file change")
        };
        assert_eq!(changes[0].path, "/w/src/a.rs");
        let item = tool_item_started(
            "w",
            "Write",
            &json!({"path": "/x/b", "content": "hi"}),
            "/w",
            ToolMeta::default(),
        );
        let ThreadItem::FileChange { changes, .. } = item else {
            panic!("not a file change")
        };
        assert_eq!(changes[0].kind, PatchChangeKind::Add);
        assert_eq!(changes[0].diff, "hi");
    }

    #[test]
    fn other_tools_are_dynamic() {
        let item = tool_item_completed(
            "r",
            "Read",
            &json!({"path": "a"}),
            "/w",
            ToolOutcome::Declined,
            ToolMeta::default(),
        );
        assert!(matches!(
            item,
            ThreadItem::DynamicToolCall {
                status: DynamicToolCallStatus::Failed,
                success: Some(false),
                ..
            }
        ));
    }

    /// A background subagent's notice as the loop writes it.
    const GLANCE_NOTICE: &str = "› ● explore#1  audit the db layer · done · haiku-5-5\n  toolu_01Hx7 · resume_task_id: explore#1 · full result below\nexplore#1 (\"audit the db layer\") finished ● — Mapped it.";

    fn todo_turn() -> Vec<AgentMessage> {
        vec![
            AgentMessage::Assistant(AssistantMessage {
                content: vec![Content::ToolCall(ToolCallContent {
                    id: "todo-1".into(),
                    name: "TodoWrite".into(),
                    arguments: json!({"todos": [{"content": "Audit the db layer", "status": "in_progress"}]}),
                    thought_signature: None,
                })],
                stop_reason: hoocode_ai_types::StopReason::ToolUse,
                timestamp: 2_000,
                ..Default::default()
            }),
            AgentMessage::ToolResult(ToolResultMessage {
                duration_ms: None,
                tool_call_id: "todo-1".into(),
                tool_name: "TodoWrite".into(),
                content: vec![],
                details: None,
                is_error: false,
                timestamp: 3_000,
            }),
        ]
    }

    #[test]
    fn a_background_notice_mid_run_keeps_one_turn_and_its_plan() {
        let mut messages = vec![user("audit the db layer")];
        messages.extend(todo_turn());
        messages.push(user(GLANCE_NOTICE));
        messages.push(AgentMessage::Assistant(AssistantMessage {
            content: vec![Content::text("done")],
            stop_reason: hoocode_ai_types::StopReason::Stop,
            timestamp: 5_000,
            ..Default::default()
        }));
        let turns = turns_from_messages(&messages, "/w");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].id, "turn-0");
        // The notice is not an item, and the person's prompt is the only user item.
        assert_eq!(
            turns[0]
                .items
                .iter()
                .filter(|i| matches!(i, ThreadItem::UserMessage { .. }))
                .count(),
            1
        );
        assert!(matches!(
            turns[0].items.last(),
            Some(ThreadItem::AgentMessage { text, .. }) if text == "done"
        ));
        // The plan is rebuilt once, under the one turn's id.
        let plans = plans_from_messages(&messages);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].0, "turn-0");
        assert_eq!(plans[0].1[0].step, "Audit the db layer");
        assert_eq!(last_turn_id(&messages).as_deref(), Some("turn-0"));
        assert_eq!(last_turn_status(&messages), Some(TurnStatus::Completed));
    }

    #[test]
    fn a_notice_at_the_start_of_a_run_starts_no_turn_of_its_own() {
        let reply = AgentMessage::Assistant(AssistantMessage {
            content: vec![Content::text("ok")],
            stop_reason: hoocode_ai_types::StopReason::Stop,
            ..Default::default()
        });
        let messages = vec![user("start"), user(GLANCE_NOTICE), reply.clone()];
        let turns = turns_from_messages(&messages, "/w");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].id, "turn-0");
        assert_eq!(last_turn_id(&messages).as_deref(), Some("turn-0"));
        assert_eq!(last_turn_status(&messages), Some(TurnStatus::Completed));
        // A notice before any prompt opens the turn it starts, with the reply
        // in it and no user item of its own.
        let lead_in = vec![user(GLANCE_NOTICE), reply.clone()];
        let turns = turns_from_messages(&lead_in, "/w");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].id, "turn-0");
        assert!(turns[0]
            .items
            .iter()
            .all(|item| !matches!(item, ThreadItem::UserMessage { .. })));
        assert!(matches!(
            turns[0].items.last(),
            Some(ThreadItem::AgentMessage { text, .. }) if text == "ok"
        ));
        assert_eq!(last_turn_id(&lead_in).as_deref(), Some("turn-0"));
        assert_eq!(last_turn_status(&lead_in), Some(TurnStatus::Completed));
        assert!(plans_from_messages(&lead_in).is_empty());
    }

    #[test]
    fn a_notice_after_compaction_starts_the_run_turn() {
        let reply = AgentMessage::Assistant(AssistantMessage {
            content: vec![Content::text("ok")],
            stop_reason: hoocode_ai_types::StopReason::Stop,
            ..Default::default()
        });
        let compaction =
            AgentMessage::CompactionSummary(hoocode_agent_types::CompactionSummaryMessage {
                summary: "earlier work".into(),
                tokens_before: 1_000,
                timestamp: 500,
                ..Default::default()
            });
        for (messages, turn_id) in [
            (
                vec![compaction, user(GLANCE_NOTICE), reply.clone()],
                "turn-1",
            ),
            (vec![user(GLANCE_NOTICE), reply], "turn-0"),
        ] {
            let turns = turns_from_messages(&messages, "/w");
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0].id, turn_id);
            assert!(matches!(
                turns[0].items.last(),
                Some(ThreadItem::AgentMessage { text, .. }) if text == "ok"
            ));
            assert_eq!(last_turn_id(&messages).as_deref(), Some(turn_id));
            assert_eq!(last_turn_status(&messages), Some(TurnStatus::Completed));
        }
    }

    #[test]
    fn a_typed_second_prompt_still_starts_a_second_turn() {
        let mut messages = vec![user("first")];
        messages.extend(todo_turn());
        messages.push(user(GLANCE_NOTICE));
        messages.push(user("second"));
        let turns = turns_from_messages(&messages, "/w");
        assert_eq!(turns.len(), 2);
        assert_eq!(
            turns.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["turn-0", "turn-4"]
        );
        assert_eq!(last_turn_id(&messages).as_deref(), Some("turn-4"));
    }

    #[test]
    fn rebuilds_turns_from_messages() {
        let messages = vec![
            user("hello"),
            AgentMessage::Assistant(AssistantMessage {
                content: vec![Content::ToolCall(ToolCallContent {
                    id: "t1".into(),
                    name: "Shell".into(),
                    arguments: json!({"command": "ls"}),
                    thought_signature: None,
                })],
                stop_reason: hoocode_ai_types::StopReason::ToolUse,
                timestamp: 2_000,
                ..Default::default()
            }),
            AgentMessage::ToolResult(ToolResultMessage {
                duration_ms: None,
                tool_call_id: "t1".into(),
                tool_name: "Shell".into(),
                content: vec![Content::text("out")],
                details: None,
                is_error: false,
                timestamp: 3_000,
            }),
            AgentMessage::Assistant(AssistantMessage {
                content: vec![Content::text("done")],
                timestamp: 4_000,
                ..Default::default()
            }),
            user("again"),
        ];
        let turns = turns_from_messages(&messages, "/w");
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].items.len(), 3);
        assert!(matches!(
            &turns[0].items[1],
            ThreadItem::CommandExecution {
                status: ItemStatus::Completed,
                ..
            }
        ));
        assert!(
            matches!(&turns[0].items[2], ThreadItem::AgentMessage { text, .. } if text == "done")
        );
        assert_eq!(preview(&messages), "hello");
        assert_eq!(
            turns_from_messages(&messages, "/w"),
            turns,
            "ids are stable"
        );
    }

    #[test]
    fn a_cut_off_wake_run_reads_in_progress() {
        // The reply closed the typed turn; the wake's notice opened a new one and the process
        // crashed before its answer. It must not read as the completed turn before it.
        let reply = AgentMessage::Assistant(AssistantMessage {
            content: vec![Content::text("done")],
            stop_reason: hoocode_ai_types::StopReason::Stop,
            timestamp: 2_000,
            ..Default::default()
        });
        let messages = vec![user("start"), reply, user(GLANCE_NOTICE)];
        assert_eq!(last_turn_id(&messages).as_deref(), Some("turn-2"));
        assert_eq!(last_turn_status(&messages), Some(TurnStatus::InProgress));
    }

    #[test]
    fn the_last_turn_status_reads_the_end_of_a_session() {
        let reply = |stop_reason| {
            AgentMessage::Assistant(AssistantMessage {
                content: vec![Content::text("x")],
                stop_reason,
                ..Default::default()
            })
        };
        use hoocode_ai_types::StopReason;
        assert_eq!(last_turn_status(&[]), None);
        assert_eq!(
            last_turn_status(&[user("a"), reply(StopReason::Stop)]),
            Some(TurnStatus::Completed)
        );
        assert_eq!(
            last_turn_status(&[user("a"), reply(StopReason::Error)]),
            Some(TurnStatus::Failed)
        );
        assert_eq!(
            last_turn_status(&[user("a"), reply(StopReason::Aborted)]),
            Some(TurnStatus::Interrupted)
        );
        // The last turn decides, and one with no reply was cut off.
        assert_eq!(
            last_turn_status(&[user("a"), reply(StopReason::Error), user("b")]),
            Some(TurnStatus::InProgress)
        );
    }

    #[test]
    fn a_tool_item_carries_its_run_state() {
        let args = json!({"command": "ls"});
        let state = |item: ThreadItem| match item {
            ThreadItem::CommandExecution { state, .. }
            | ThreadItem::FileChange { state, .. }
            | ThreadItem::DynamicToolCall { state, .. } => state,
            _ => None,
        };
        let started = tool_item_started("c1", "Shell", &args, "/w", ToolMeta::default());
        assert_eq!(state(started), Some(RunState::Running));
        for tool in ["Shell", "Write", "Grep"] {
            let declined = tool_item_completed(
                "c1",
                tool,
                &args,
                "/w",
                ToolOutcome::Declined,
                ToolMeta::default(),
            );
            assert_eq!(state(declined), Some(RunState::Stopped), "{tool}");
        }
        let result = AgentToolResult {
            content: vec![Content::text("no")],
            details: json!({}),
            terminate: false,
        };
        let failed = tool_item_completed(
            "c1",
            "Grep",
            &args,
            "/w",
            ToolOutcome::Done {
                result: &result,
                is_error: true,
            },
            ToolMeta::default(),
        );
        assert_eq!(state(failed), Some(RunState::Failed));
    }

    #[test]
    fn a_plugin_or_mcp_tool_is_dynamic_whatever_its_name() {
        // A plugin tool named `Shell` is not the built-in command: its origin decides.
        let plugin = ToolOrigin::Plugin {
            plugin: "docs".into(),
            tool: "Shell".into(),
        };
        assert!(matches!(
            tool_kind("Shell", Some(&plugin)),
            ToolKind::Dynamic
        ));
        assert!(matches!(
            tool_kind("Shell", Some(&ToolOrigin::BuiltIn)),
            ToolKind::Command
        ));
        assert!(matches!(tool_kind("Shell", None), ToolKind::Command));
        let args = json!({"command": "ls"});
        let item = tool_item_started(
            "p1",
            "Shell",
            &args,
            "/w",
            ToolMeta {
                origin: Some(&plugin),
                render: Some("web-fetch"),
            },
        );
        let value = serde_json::to_value(&item).unwrap();
        assert_eq!(value["type"], "dynamicToolCall", "{value}");
        assert_eq!(
            value["origin"],
            json!({"kind": "plugin", "plugin": "docs", "tool": "Shell"})
        );
        assert_eq!(value["render"], "web-fetch");
    }

    #[test]
    fn a_built_in_item_forwards_its_origin_and_no_render_when_it_has_none() {
        let args = json!({"path": "src/a.rs"});
        let item = tool_item_started(
            "e1",
            "Edit",
            &args,
            "/w",
            ToolMeta {
                origin: Some(&ToolOrigin::BuiltIn),
                render: None,
            },
        );
        let value = serde_json::to_value(&item).unwrap();
        assert_eq!(value["type"], "fileChange", "{value}");
        assert_eq!(value["origin"], json!({"kind": "builtIn"}));
        assert!(value.get("render").is_none(), "{value}");
        let done = tool_item_completed(
            "e1",
            "Edit",
            &args,
            "/w",
            ToolOutcome::Declined,
            ToolMeta::default(),
        );
        assert!(serde_json::to_value(&done).unwrap().get("origin").is_none());
    }

    #[test]
    fn only_a_built_in_todo_write_sets_a_plan() {
        let args = json!({"todos": [
            {"content": "  Read the spec ", "status": "completed"},
            {"content": "Write it", "status": "in_progress", "activeForm": "Writing it"},
            {"content": "Ship it", "status": "pending"}
        ]});
        let plan = plan_of("TodoWrite", None, &args).unwrap();
        let steps: Vec<(&str, TurnPlanStepStatus)> =
            plan.iter().map(|s| (s.step.as_str(), s.status)).collect();
        assert_eq!(
            steps,
            [
                ("Read the spec", TurnPlanStepStatus::Completed),
                ("Write it", TurnPlanStepStatus::InProgress),
                ("Ship it", TurnPlanStepStatus::Pending)
            ]
        );
        assert!(plan_of("TodoWrite", Some(&ToolOrigin::BuiltIn), &args).is_some());
        let plugin = ToolOrigin::Plugin {
            plugin: "p".into(),
            tool: "TodoWrite".into(),
        };
        assert!(plan_of("TodoWrite", Some(&plugin), &args).is_none());
        assert!(plan_of("Write", None, &args).is_none());
        let bad = json!({"todos": [{"content": "x", "status": "later"}]});
        assert!(plan_of("TodoWrite", None, &bad).is_none());
        assert_eq!(plan_of("TodoWrite", None, &json!({})), Some(vec![]));
    }

    #[test]
    fn plans_are_rebuilt_per_turn_and_the_last_in_a_turn_wins() {
        let todo = |id: &str, step: &str, status: &str| {
            AgentMessage::Assistant(AssistantMessage {
                content: vec![Content::ToolCall(ToolCallContent {
                    id: id.into(),
                    name: "TodoWrite".into(),
                    arguments: json!({"todos": [{"content": step, "status": status}]}),
                    thought_signature: None,
                })],
                stop_reason: hoocode_ai_types::StopReason::ToolUse,
                ..Default::default()
            })
        };
        let result = |id: &str, is_error: bool| {
            AgentMessage::ToolResult(ToolResultMessage {
                duration_ms: None,
                tool_call_id: id.into(),
                tool_name: "TodoWrite".into(),
                content: vec![],
                details: None,
                is_error,
                timestamp: 0,
            })
        };
        let messages = vec![
            user("one"),
            todo("a", "Plan A", "in_progress"),
            result("a", false),
            todo("b", "Plan A", "completed"),
            result("b", false),
            user("two"),
            // A failed call sets no plan.
            todo("c", "Failed", "pending"),
            result("c", true),
            user("three"),
            todo("d", "Plan C", "pending"),
            result("d", false),
        ];
        let plans = plans_from_messages(&messages);
        let summary: Vec<(&str, &str, TurnPlanStepStatus)> = plans
            .iter()
            .map(|(id, plan)| (id.as_str(), plan[0].step.as_str(), plan[0].status))
            .collect();
        assert_eq!(
            summary,
            [
                ("turn-0", "Plan A", TurnPlanStepStatus::Completed),
                ("turn-8", "Plan C", TurnPlanStepStatus::Pending)
            ]
        );
        // The ids are the rebuilt turns' ids.
        let turns = turns_from_messages(&messages, "/w");
        assert_eq!(turns[0].id, "turn-0");
        assert_eq!(turns[2].id, "turn-8");
        assert_eq!(last_turn_id(&messages).as_deref(), Some("turn-8"));
        assert_eq!(last_turn_id(&[]), None);
    }

    #[test]
    fn written_paths_are_absolute_and_only_for_built_in_writes() {
        let args = json!({"path": "docs/a.md"});
        assert_eq!(
            written_path("Write", None, &args, "/w").as_deref(),
            Some("/w/docs/a.md")
        );
        assert_eq!(
            written_path("Edit", None, &json!({"file_path": "/x/b.rs"}), "/w").as_deref(),
            Some("/x/b.rs")
        );
        assert!(written_path("Read", None, &args, "/w").is_none());
        assert!(written_path("Write", None, &json!({}), "/w").is_none());
        let mcp = ToolOrigin::Mcp {
            server: "s".into(),
            tool: "Write".into(),
            plugin: None,
        };
        assert!(written_path("Write", Some(&mcp), &args, "/w").is_none());
        let mut written = vec![];
        note_written(&mut written, "/a".into());
        note_written(&mut written, "/b".into());
        note_written(&mut written, "/a".into());
        assert_eq!(written, ["/a", "/b"]);
    }

    #[test]
    fn a_result_file_kind_comes_from_its_extension() {
        for (path, kind) in [
            ("/w/a.md", ResultFileKind::Markdown),
            ("/w/A.MARKDOWN", ResultFileKind::Markdown),
            ("/w/page.html", ResultFileKind::Html),
            ("/w/p.PNG", ResultFileKind::Image),
            ("/w/d.svg", ResultFileKind::Image),
            ("/w/r.pdf", ResultFileKind::Pdf),
            ("/w/main.rs", ResultFileKind::Code),
            ("/w/c.json", ResultFileKind::Code),
            ("/w/notes.txt", ResultFileKind::Other),
            ("/w/Makefile", ResultFileKind::Other),
        ] {
            assert_eq!(result_kind(path), kind, "{path}");
        }
    }

    #[test]
    fn the_markdown_title_is_the_first_heading_outside_fences_and_front_matter() {
        assert_eq!(markdown_heading("# Plan\n## Two").as_deref(), Some("Plan"));
        assert_eq!(
            markdown_heading("intro\n\n### Deep ###\n").as_deref(),
            Some("Deep")
        );
        assert_eq!(
            markdown_heading("---\ntitle: x\n# not this\n---\n# Real").as_deref(),
            Some("Real")
        );
        assert_eq!(
            markdown_heading("```\n# comment\n```\n~~~\n# also\n~~~\n  # Indented").as_deref(),
            Some("Indented")
        );
        assert_eq!(
            markdown_heading("#hashtag\n    # code\n#\n####### seven"),
            None
        );
    }

    #[test]
    fn result_file_items_skip_missing_files_and_fall_back_to_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::write(path("report.md"), "# Q4 report\n").unwrap();
        std::fs::write(path("plain.md"), "no heading here").unwrap();
        std::fs::write(path("main.rs"), "# not markdown").unwrap();
        let written = vec![
            path("report.md"),
            path("gone.md"),
            path("plain.md"),
            path("main.rs"),
        ];
        let titles: Vec<(String, String, ResultFileKind)> = result_file_items("t", &written)
            .into_iter()
            .map(|item| match item {
                ThreadItem::ResultFile {
                    id, title, kind, ..
                } => (id, title, kind),
                other => panic!("not a result file: {other:?}"),
            })
            .collect();
        assert_eq!(
            titles,
            [
                (
                    "t-file-0".into(),
                    "Q4 report".into(),
                    ResultFileKind::Markdown
                ),
                (
                    "t-file-1".into(),
                    "plain.md".into(),
                    ResultFileKind::Markdown
                ),
                ("t-file-2".into(), "main.rs".into(), ResultFileKind::Code),
            ]
        );
    }

    #[test]
    fn a_rebuilt_turn_ends_with_its_result_files() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        std::fs::write(dir.path().join("a.md"), "# A").unwrap();
        let write = |id: &str, path: &str| {
            AgentMessage::Assistant(AssistantMessage {
                content: vec![Content::ToolCall(ToolCallContent {
                    id: id.into(),
                    name: "Write".into(),
                    arguments: json!({"path": path, "content": "x"}),
                    thought_signature: None,
                })],
                stop_reason: hoocode_ai_types::StopReason::ToolUse,
                ..Default::default()
            })
        };
        let result = |id: &str, is_error: bool| {
            AgentMessage::ToolResult(ToolResultMessage {
                duration_ms: None,
                tool_call_id: id.into(),
                tool_name: "Write".into(),
                content: vec![Content::text("ok")],
                details: None,
                is_error,
                timestamp: 0,
            })
        };
        let messages = vec![
            user("one"),
            write("w1", "a.md"),
            result("w1", false),
            write("w2", "a.md"),
            result("w2", true),
            user("two"),
            write("w3", "a.md"),
            result("w3", true),
        ];
        let turns = turns_from_messages(&messages, &cwd);
        let files = |turn: &Turn| -> Vec<String> {
            turn.items
                .iter()
                .filter_map(|i| match i {
                    ThreadItem::ResultFile { id, title, .. } => Some(format!("{id} {title}")),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(files(&turns[0]), ["turn-0-file-0 A"]);
        assert!(files(&turns[1]).is_empty(), "a failed write is no result");
        assert!(matches!(
            turns[0].items.last(),
            Some(ThreadItem::ResultFile { .. })
        ));
    }
}
