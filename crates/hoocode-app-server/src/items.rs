//! hoocode messages and tool calls → Codex thread items. Pure functions.

use hoocode_agent_types::{AgentMessage, AgentToolResult, ToolOrigin};
use hoocode_ai_types::{Content, UserContent};
use hoocode_app_server_protocol::{
    DynamicToolCallStatus, FileUpdateChange, ItemStatus, PatchChangeKind, RunState, ThreadItem,
    Turn, TurnStatus, UserInput,
};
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
    let raw = hoocode_code_permissions::mutation_path(args).unwrap_or_default();
    let path = if raw.is_empty() || std::path::Path::new(&raw).is_absolute() {
        raw
    } else {
        std::path::Path::new(cwd)
            .join(&raw)
            .to_string_lossy()
            .into_owned()
    };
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

/// Rebuild turns from a saved session's messages. A turn starts at each user
/// message; item ids are derived from positions so they are stable across reads.
pub fn turns_from_messages(messages: &[AgentMessage], cwd: &str) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    let mut pending_tools: Vec<(String, String, Value, usize)> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        match message {
            AgentMessage::User(user) => {
                let turn_id = format!("turn-{index}");
                turns.push(Turn {
                    id: turn_id.clone(),
                    items: vec![user_message_item(&format!("{turn_id}-user"), &user.content)],
                    status: TurnStatus::Completed,
                    error: None,
                    started_at: Some(user.timestamp / 1000),
                    completed_at: None,
                    duration_ms: None,
                });
                pending_tools.clear();
            }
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
    turns
}

/// The last turn's status, read from the end of a saved session (`None`: no turn yet). A turn
/// whose user message has no assistant reply after it was cut off, so it reads `inProgress`;
/// on an idle thread [`RunState::of_thread`] calls that `stopped`.
pub fn last_turn_status(messages: &[AgentMessage]) -> Option<TurnStatus> {
    let start = messages
        .iter()
        .rposition(|m| matches!(m, AgentMessage::User(_)))?;
    let last_reply = messages[start..].iter().rev().find_map(|m| match m {
        AgentMessage::Assistant(a) => Some(a.stop_reason.clone()),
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
}
