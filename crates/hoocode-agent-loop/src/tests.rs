#![allow(clippy::disallowed_methods)] // test code: #[tokio::test] expands to a runtime builder
//! Port of hoocode `packages/agent/test/agent-loop.test.ts`.

use super::*;
use hoocode_ai_stream::create_assistant_message_event_stream;
use hoocode_ai_types::{Model, ModelCost, ToolCallContent, Usage};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Duration;

fn create_model() -> Model {
    Model {
        id: "mock".into(),
        name: "mock".into(),
        api: "openai-responses".into(),
        provider: "openai".into(),
        base_url: "https://example.invalid".into(),
        reasoning: false,
        thinking_level_map: None,
        input: vec!["text".into()],
        cost: ModelCost::default(),
        context_window: 8192,
        max_tokens: 2048,
        headers: None,
        compat: None,
    }
}

fn assistant(content: Vec<Content>, stop_reason: StopReason) -> AssistantMessage {
    AssistantMessage {
        content,
        api: "openai-responses".into(),
        provider: "openai".into(),
        model: "mock".into(),
        usage: Usage::default(),
        stop_reason,
        timestamp: ai_types::now_ms(),
        ..Default::default()
    }
}

fn text(t: &str) -> AssistantMessage {
    assistant(vec![Content::text(t)], StopReason::Stop)
}

fn tool_calls(calls: &[(&str, &str, serde_json::Value)]) -> AssistantMessage {
    assistant(
        calls
            .iter()
            .map(|(id, name, args)| {
                Content::ToolCall(ToolCallContent {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: args.clone(),
                    thought_signature: None,
                })
            })
            .collect(),
        StopReason::ToolUse,
    )
}

fn user(t: &str) -> AgentMessage {
    AgentMessage::user_text(t)
}

/// `identityConverter`: keep user/assistant/toolResult.
fn identity_config() -> AgentLoopConfig {
    let mut config = AgentLoopConfig::new(create_model());
    config.convert_to_llm = Some(Box::new(default_convert_to_llm));
    config
}

/// A `MockAssistantStream` stream function: call `n` gets `respond(n, context)`
/// as its `done` message. Returns the call counter.
fn mock_stream(
    config: &mut AgentLoopConfig,
    respond: impl Fn(usize, &ai_types::Context) -> AssistantMessage + Send + Sync + 'static,
) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    config.stream_fn = Some(Box::new(move |_model, context, _options| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        let message = respond(n, &context);
        let stream = create_assistant_message_event_stream();
        stream.push(AssistantMessageEvent::Done { message });
        Ok(stream)
    }));
    calls
}

type ToolFn = dyn Fn(serde_json::Value) -> Result<AgentToolResult, BoxError> + Send + Sync;

fn tool(
    name: &str,
    run: impl Fn(serde_json::Value) -> Result<AgentToolResult, BoxError> + Send + Sync + 'static,
) -> AgentTool {
    let run: Arc<ToolFn> = Arc::new(run);
    AgentTool::new(
        name,
        format!("{name} tool"),
        serde_json::json!({"type": "object", "properties": {"value": {"type": "string"}}}),
        Box::new(move |_id, args, _signal, _update| run(args)),
    )
}

fn echo_result(prefix: &str, args: &serde_json::Value) -> AgentToolResult {
    AgentToolResult {
        content: vec![Content::text(format!("{prefix}{}", value_of(args)))],
        details: serde_json::json!({"value": args["value"]}),
        terminate: false,
    }
}

fn value_of(args: &serde_json::Value) -> String {
    match &args["value"] {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn context_with(tools: Vec<AgentTool>) -> AgentContext {
    AgentContext::new(String::new(), vec![], tools)
}

async fn collect(mut stream: AgentEventStream) -> (Vec<AgentEvent>, Vec<AgentMessage>) {
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    let messages = stream.final_result().await.expect("the run succeeded");
    (events, messages)
}

fn event_type(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::AgentStart => "agent_start",
        AgentEvent::TurnStart => "turn_start",
        AgentEvent::MessageStart { .. } => "message_start",
        AgentEvent::MessageUpdate { .. } => "message_update",
        AgentEvent::MessageEnd { .. } => "message_end",
        AgentEvent::ToolExecutionStart { .. } => "tool_execution_start",
        AgentEvent::ToolExecutionUpdate { .. } => "tool_execution_update",
        AgentEvent::ToolExecutionEnd { .. } => "tool_execution_end",
        AgentEvent::TurnEnd { .. } => "turn_end",
        AgentEvent::AgentEnd { .. } => "agent_end",
    }
}

fn roles(messages: &[AgentMessage]) -> Vec<&'static str> {
    messages.iter().map(|m| m.role()).collect()
}

fn text_of(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// agentLoop with AgentMessage
// ---------------------------------------------------------------------------

#[tokio::test]
async fn emits_events_with_agent_message_types() {
    let mut config = identity_config();
    mock_stream(&mut config, |_, _| text("Hi there!"));
    let context = AgentContext::new("You are helpful.".into(), vec![], vec![]);
    let (events, messages) = collect(agent_loop(vec![user("Hello")], context, config)).await;

    assert_eq!(roles(&messages), ["user", "assistant"]);
    let types: Vec<_> = events.iter().map(event_type).collect();
    for t in [
        "agent_start",
        "turn_start",
        "message_start",
        "message_end",
        "turn_end",
        "agent_end",
    ] {
        assert!(types.contains(&t), "{t}");
    }
}

/// Listeners get each update without the provider's `partial` (keeping it would make the
/// provider copy the message on every write); the JSON form still carries it, as before.
#[tokio::test]
async fn updates_do_not_hand_listeners_the_providers_partial() {
    let mut config = identity_config();
    config.stream_fn = Some(Box::new(|_model, _context, _options| {
        let stream = create_assistant_message_event_stream();
        let start = std::sync::Arc::new(assistant(vec![], StopReason::Stop));
        let partial = std::sync::Arc::new(text("Hi"));
        stream.push(AssistantMessageEvent::Start { partial: start });
        stream.push(AssistantMessageEvent::TextDelta {
            partial: partial.clone(),
            index: 0,
            delta: "Hi".into(),
        });
        stream.push(AssistantMessageEvent::Done {
            message: (*partial).clone(),
        });
        Ok(stream)
    }));
    let (events, _) = collect(agent_loop(
        vec![user("Hello")],
        context_with(vec![]),
        config,
    ))
    .await;
    let update = events
        .iter()
        .find(|e| matches!(e, AgentEvent::MessageUpdate { .. }))
        .expect("an update");
    let AgentEvent::MessageUpdate {
        assistant_message_event,
        message,
    } = update
    else {
        unreachable!()
    };
    assert!(assistant_message_event
        .partial()
        .is_some_and(|p| p.content.is_empty()));
    let AgentMessage::Assistant(shown) = message.as_ref() else {
        panic!("an assistant message");
    };
    assert_eq!(text_of(&shown.content), "Hi");
    let json = update.to_json();
    assert_eq!(
        json["assistantMessageEvent"]["partial"], json["message"],
        "the wire form still carries the message so far"
    );
    assert_eq!(json["assistantMessageEvent"]["delta"], "Hi");
}

#[tokio::test]
async fn handles_custom_message_types_via_convert_to_llm() {
    let converted = Arc::new(Mutex::new(Vec::<Message>::new()));
    let mut config = AgentLoopConfig::new(create_model());
    let sink = converted.clone();
    config.convert_to_llm = Some(Box::new(move |messages| {
        let out = default_convert_to_llm(messages)?;
        *sink.lock().unwrap() = out.clone();
        Ok(out)
    }));
    mock_stream(&mut config, |_, _| text("Response"));
    let notification = AgentMessage::Custom(CustomMessage {
        custom_type: "notification".into(),
        content: vec![Content::text("This is a notification")].into(),
        display: true,
        details: None,
        timestamp: 0,
    });
    let context = AgentContext::new("You are helpful.".into(), vec![notification], vec![]);
    collect(agent_loop(vec![user("Hello")], context, config)).await;

    let converted = converted.lock().unwrap();
    assert_eq!(converted.len(), 1);
    assert!(matches!(converted[0], Message::User(_)));
}

#[tokio::test]
async fn applies_transform_context_before_convert_to_llm() {
    let transformed = Arc::new(AtomicUsize::new(0));
    let converted = Arc::new(AtomicUsize::new(0));
    let mut config = AgentLoopConfig::new(create_model());
    let t = transformed.clone();
    config.transform_context = Some(Box::new(move |messages, _signal| {
        let kept = messages[messages.len() - 2..].to_vec();
        t.store(kept.len(), Ordering::SeqCst);
        Ok(kept)
    }));
    let c = converted.clone();
    config.convert_to_llm = Some(Box::new(move |messages| {
        let out = default_convert_to_llm(messages)?;
        c.store(out.len(), Ordering::SeqCst);
        Ok(out)
    }));
    mock_stream(&mut config, |_, _| text("Response"));
    let context = AgentContext::new(
        "You are helpful.".into(),
        vec![
            user("old message 1"),
            AgentMessage::Assistant(text("old response 1")),
            user("old message 2"),
            AgentMessage::Assistant(text("old response 2")),
        ],
        vec![],
    );
    collect(agent_loop(vec![user("new message")], context, config)).await;
    assert_eq!(transformed.load(Ordering::SeqCst), 2);
    assert_eq!(converted.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn handles_tool_calls_and_results() {
    let executed = Arc::new(Mutex::new(Vec::<String>::new()));
    let e = executed.clone();
    let echo = tool("echo", move |args| {
        e.lock().unwrap().push(value_of(&args));
        Ok(echo_result("echoed: ", &args))
    });
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[("tool-1", "echo", serde_json::json!({"value": "hello"}))]),
        _ => text("done"),
    });
    let (events, _) = collect(agent_loop(
        vec![user("echo something")],
        context_with(vec![echo]),
        config,
    ))
    .await;

    assert_eq!(*executed.lock().unwrap(), ["hello"]);
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolExecutionStart { .. })));
    let end = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolExecutionEnd { is_error, .. } => Some(*is_error),
            _ => None,
        })
        .expect("tool_execution_end");
    assert!(!end);
}

/// `validateToolArguments` in `prepareToolCall`: TypeBox-style conversion
/// before execution, and TypeBox's error text as the tool result on failure.
#[tokio::test]
async fn converts_arguments_and_reports_validation_errors() {
    let executed = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let e = executed.clone();
    let mut count = tool("count", move |args| {
        e.lock().unwrap().push(args.clone());
        Ok(echo_result("ok: ", &args))
    });
    count.parameters = serde_json::json!({
        "type": "object",
        "properties": {"n": {"type": "integer", "minimum": 1}},
        "required": ["n"]
    });
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[
            ("tool-1", "count", serde_json::json!({"n": "3"})),
            ("tool-2", "count", serde_json::json!({"n": 0})),
        ]),
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(
        vec![user("count")],
        context_with(vec![count]),
        config,
    ))
    .await;
    assert_eq!(*executed.lock().unwrap(), [serde_json::json!({"n": 3})]);
    let failed = messages
        .iter()
        .filter_map(|m| match m.extract_message() {
            Some(ai_types::Message::ToolResult(r)) if r.is_error => Some(text_of(&r.content)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        failed,
        ["Validation failed for tool \"count\":\n  - n: must be >= 1\n\nReceived arguments:\n{\n  \"n\": 0\n}"]
    );
}

#[tokio::test]
async fn executes_mutated_before_tool_call_args_without_revalidation() {
    let executed = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let e = executed.clone();
    let echo = tool("echo", move |args| {
        e.lock().unwrap().push(args["value"].clone());
        Ok(echo_result("echoed: ", &args))
    });
    let mut config = identity_config();
    config.before_tool_call = Some(Box::new(|ctx, _signal| {
        ctx.args["value"] = serde_json::json!(123);
        Ok(None)
    }));
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[("tool-1", "echo", serde_json::json!({"value": "hello"}))]),
        _ => text("done"),
    });
    collect(agent_loop(
        vec![user("echo something")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    assert_eq!(*executed.lock().unwrap(), [serde_json::json!(123)]);
}

#[tokio::test]
async fn prepares_tool_arguments_before_execution() {
    let executed = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let e = executed.clone();
    let mut edit = tool("Edit", move |args| {
        e.lock().unwrap().push(args["edits"].clone());
        Ok(AgentToolResult {
            content: vec![Content::text("edited")],
            details: serde_json::Value::Null,
            terminate: false,
        })
    });
    edit.prepare_arguments = Some(Arc::new(|args| {
        let (Some(old), Some(new)) = (args["oldText"].as_str(), args["newText"].as_str()) else {
            return args;
        };
        let mut edits = args["edits"].as_array().cloned().unwrap_or_default();
        edits.push(serde_json::json!({"oldText": old, "newText": new}));
        serde_json::json!({ "edits": edits })
    }));
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[(
            "tool-1",
            "Edit",
            serde_json::json!({"oldText": "before", "newText": "after"}),
        )]),
        _ => text("done"),
    });
    collect(agent_loop(
        vec![user("edit something")],
        context_with(vec![edit]),
        config,
    ))
    .await;
    assert_eq!(
        *executed.lock().unwrap(),
        [serde_json::json!([{"oldText": "before", "newText": "after"}])]
    );
}

/// A tool whose "first" call blocks until "second" runs (proving overlap) or a
/// timeout passes; returns (tool, parallel_observed).
/// `wait` bounds how long "first" waits: long for the parallel cases (the gate
/// opens as soon as "second" runs), short where the calls must be sequential.
fn gated_tool(name: &str, wait: Duration) -> (AgentTool, Arc<AtomicBool>) {
    let parallel = Arc::new(AtomicBool::new(false));
    let first_resolved = Arc::new(AtomicBool::new(false));
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let p = parallel.clone();
    let tool = tool(name, move |args| {
        let (lock, cvar) = &*gate;
        match value_of(&args).as_str() {
            "first" => {
                let guard = lock.lock().unwrap();
                let (guard, _) = cvar
                    .wait_timeout_while(guard, wait, |released| !*released)
                    .unwrap();
                drop(guard);
                // In TS the released promise resumes only after "second"
                // has returned; give "second" that head start here.
                std::thread::sleep(Duration::from_millis(50));
                first_resolved.store(true, Ordering::SeqCst);
            }
            "second" => {
                if !first_resolved.load(Ordering::SeqCst) {
                    p.store(true, Ordering::SeqCst);
                }
                *lock.lock().unwrap() = true;
                cvar.notify_all();
            }
            _ => {}
        }
        Ok(echo_result("echoed: ", &args))
    });
    (tool, parallel)
}

fn first_and_second(name: &'static str) -> impl Fn(usize, &ai_types::Context) -> AssistantMessage {
    move |n, _| match n {
        0 => tool_calls(&[
            ("tool-1", name, serde_json::json!({"value": "first"})),
            ("tool-2", name, serde_json::json!({"value": "second"})),
        ]),
        _ => text("done"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emits_tool_execution_end_in_completion_order_but_results_in_source_order() {
    let (echo, parallel) = gated_tool("echo", Duration::from_secs(10));
    let mut config = identity_config();
    config.tool_execution = ToolExecutionMode::Parallel;
    mock_stream(&mut config, first_and_second("echo"));
    let (events, _) = collect(agent_loop(
        vec![user("echo both")],
        context_with(vec![echo]),
        config,
    ))
    .await;

    let end_ids: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    let result_ids: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageEnd {
                message: AgentMessage::ToolResult(r),
            } => Some(r.tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    let turn_ids: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnEnd { tool_results, .. } => Some(tool_results),
            _ => None,
        })
        .flatten()
        .map(|r| r.tool_call_id.as_str())
        .collect();
    assert!(parallel.load(Ordering::SeqCst));
    assert_eq!(end_ids, ["tool-2", "tool-1"]);
    assert_eq!(result_ids, ["tool-1", "tool-2"]);
    assert_eq!(turn_ids, ["tool-1", "tool-2"]);
}

#[tokio::test]
async fn injects_queued_messages_after_all_tool_calls_complete() {
    let executed = Arc::new(Mutex::new(Vec::<String>::new()));
    let e = executed.clone();
    let echo = tool("echo", move |args| {
        e.lock().unwrap().push(value_of(&args));
        Ok(echo_result("ok:", &args))
    });
    let mut config = identity_config();
    config.tool_execution = ToolExecutionMode::Sequential;
    let delivered = Arc::new(AtomicBool::new(false));
    let seen = executed.clone();
    config.get_steering_messages = Some(Box::new(move || {
        if !seen.lock().unwrap().is_empty() && !delivered.swap(true, Ordering::SeqCst) {
            return Ok(vec![user("interrupt")]);
        }
        Ok(vec![])
    }));
    let saw_interrupt = Arc::new(AtomicBool::new(false));
    let saw = saw_interrupt.clone();
    mock_stream(&mut config, move |n, context| {
        if n == 1 {
            let found = context.messages.iter().any(
                |m| matches!(m, Message::User(u) if text_of(&u.content.blocks()) == "interrupt"),
            );
            saw.store(found, Ordering::SeqCst);
        }
        first_and_second("echo")(n, context)
    });
    let (events, _) = collect(agent_loop(
        vec![user("start")],
        context_with(vec![echo]),
        config,
    ))
    .await;

    assert_eq!(*executed.lock().unwrap(), ["first", "second"]);
    let ends: Vec<bool> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionEnd { is_error, .. } => Some(*is_error),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [false, false]);
    let sequence: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageStart {
                message: AgentMessage::ToolResult(r),
            } => Some(format!("tool:{}", r.tool_call_id)),
            AgentEvent::MessageStart {
                message: AgentMessage::User(u),
            } => Some(text_of(&u.content.blocks())),
            _ => None,
        })
        .collect();
    let at = |s: &str| sequence.iter().position(|x| x == s).unwrap();
    assert!(at("tool:tool-1") < at("interrupt"));
    assert!(at("tool:tool-2") < at("interrupt"));
    assert!(saw_interrupt.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forces_sequential_execution_when_a_tool_is_sequential_under_parallel_config() {
    let (mut slow, parallel) = gated_tool("slow", Duration::from_millis(300));
    slow.execution_mode = Some(ToolExecutionMode::Sequential);
    let mut config = identity_config();
    mock_stream(&mut config, first_and_second("slow"));
    collect(agent_loop(
        vec![user("run both")],
        context_with(vec![slow]),
        config,
    ))
    .await;
    assert!(!parallel.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forces_sequential_execution_when_one_of_several_tools_is_sequential() {
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let o = order.clone();
    let mut slow = tool("slow", move |args| {
        o.lock().unwrap().push(format!("slow:{}", value_of(&args)));
        std::thread::sleep(Duration::from_millis(30));
        Ok(echo_result("slow: ", &args))
    });
    slow.execution_mode = Some(ToolExecutionMode::Sequential);
    let o = order.clone();
    let fast = tool("fast", move |args| {
        o.lock().unwrap().push(format!("fast:{}", value_of(&args)));
        Ok(echo_result("fast: ", &args))
    });
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[
            ("tool-1", "slow", serde_json::json!({"value": "a"})),
            ("tool-2", "fast", serde_json::json!({"value": "b"})),
        ]),
        _ => text("done"),
    });
    collect(agent_loop(
        vec![user("run both")],
        context_with(vec![slow, fast]),
        config,
    ))
    .await;
    let order = order.lock().unwrap();
    assert_eq!(order[0], "slow:a");
    assert!(order.contains(&"fast:b".to_string()));
}

/// `ordered_start` tools begin in call order (a JS `execute` runs synchronously
/// up to its first `await`): "second" starts only once "first" reached its
/// dispatch point, even though "first" is slow to get there, and the two
/// still overlap afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordered_start_tools_begin_in_call_order_and_then_overlap() {
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let o = order.clone();
    let mut echo = tool("echo", move |args| {
        let value = value_of(&args);
        if value == "first" {
            std::thread::sleep(Duration::from_millis(100));
        }
        o.lock().unwrap().push(format!("{value}:start"));
        hoocode_agent_types::dispatch::dispatch_point();
        if value == "first" {
            std::thread::sleep(Duration::from_millis(100));
        }
        o.lock().unwrap().push(format!("{value}:end"));
        Ok(echo_result("echoed: ", &args))
    });
    echo.ordered_start = true;
    let mut config = identity_config();
    config.tool_execution = ToolExecutionMode::Parallel;
    mock_stream(&mut config, first_and_second("echo"));
    collect(agent_loop(
        vec![user("echo both")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    assert_eq!(
        *order.lock().unwrap(),
        ["first:start", "second:start", "second:end", "first:end"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allows_parallel_execution_when_all_tools_are_parallel() {
    let (mut echo, parallel) = gated_tool("echo", Duration::from_secs(10));
    echo.execution_mode = Some(ToolExecutionMode::Parallel);
    let mut config = identity_config();
    mock_stream(&mut config, first_and_second("echo"));
    collect(agent_loop(
        vec![user("echo both")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    assert!(parallel.load(Ordering::SeqCst));
}

#[tokio::test]
async fn uses_prepare_next_turn_snapshot_before_continuing() {
    let echo = tool("echo", |args| Ok(echo_result("echoed: ", &args)));
    let mut config = identity_config();
    let prepared = AtomicBool::new(false);
    config.prepare_next_turn = Some(Box::new(move |turn| {
        if prepared.swap(true, Ordering::SeqCst) {
            return Ok(None);
        }
        Ok(Some(AgentLoopTurnUpdate {
            context: Some(AgentContext::new_with_tools(
                "second prompt".into(),
                turn.context.messages.clone(),
                turn.context.tools.clone(),
            )),
            model: None,
            thinking_level: None,
        }))
    }));
    let second_prompt = Arc::new(Mutex::new(String::new()));
    let sp = second_prompt.clone();
    let calls = mock_stream(&mut config, move |n, context| {
        if n == 1 {
            *sp.lock().unwrap() = context.system_prompt.clone();
        }
        match n {
            0 => tool_calls(&[("tool-1", "echo", serde_json::json!({"value": "hello"}))]),
            _ => text("done"),
        }
    });
    let context = AgentContext::new("first prompt".into(), vec![], vec![echo]);
    collect(agent_loop(vec![user("echo something")], context, config)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(*second_prompt.lock().unwrap(), "second prompt");
}

#[tokio::test]
async fn prepare_next_turn_can_switch_model_and_thinking_level() {
    let echo = tool("echo", |args| Ok(echo_result("echoed: ", &args)));
    let mut config = identity_config();
    config.reasoning = Some(ThinkingLevel::High);
    config.prepare_next_turn = Some(Box::new(|_| {
        let mut model = create_model();
        model.id = "next".into();
        Ok(Some(AgentLoopTurnUpdate {
            context: None,
            model: Some(model),
            thinking_level: Some(ThinkingLevel::Off),
        }))
    }));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    config.stream_fn = Some(Box::new(move |model, _context, options| {
        s.lock()
            .unwrap()
            .push((model.id.clone(), options.reasoning.clone()));
        let message = match c.fetch_add(1, Ordering::SeqCst) {
            0 => tool_calls(&[("tool-1", "echo", serde_json::json!({"value": "x"}))]),
            _ => text("done"),
        };
        let stream = create_assistant_message_event_stream();
        stream.push(AssistantMessageEvent::Done { message });
        Ok(stream)
    }));
    collect(agent_loop(
        vec![user("go")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    assert_eq!(
        *seen.lock().unwrap(),
        [
            ("mock".to_string(), Some(ThinkingLevel::High)),
            ("next".to_string(), None)
        ]
    );
}

#[tokio::test]
async fn stops_after_the_current_turn_when_should_stop_after_turn_returns_true() {
    let executed = Arc::new(Mutex::new(Vec::<String>::new()));
    let e = executed.clone();
    let echo = tool("echo", move |args| {
        e.lock().unwrap().push(value_of(&args));
        Ok(echo_result("echoed: ", &args))
    });
    let steering_polls = Arc::new(AtomicUsize::new(0));
    let follow_up_polls = Arc::new(AtomicUsize::new(0));
    let callback = Arc::new(Mutex::new((
        Vec::<String>::new(),
        Vec::<&'static str>::new(),
    )));
    let mut config = identity_config();
    let sp = steering_polls.clone();
    config.get_steering_messages = Some(Box::new(move || {
        sp.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }));
    let fp = follow_up_polls.clone();
    config.get_follow_up_messages = Some(Box::new(move || {
        fp.fetch_add(1, Ordering::SeqCst);
        Ok(vec![user("follow up should stay queued")])
    }));
    let cb = callback.clone();
    config.should_stop_after_turn = Some(Box::new(move |turn| {
        *cb.lock().unwrap() = (
            turn.tool_results
                .iter()
                .map(|r| r.tool_call_id.clone())
                .collect(),
            roles(&turn.context.messages),
        );
        Ok(true)
    }));
    let calls = mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[("tool-1", "echo", serde_json::json!({"value": "hello"}))]),
        _ => text("should not run"),
    });
    let (events, messages) = collect(agent_loop(
        vec![user("echo something")],
        context_with(vec![echo]),
        config,
    ))
    .await;

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(*executed.lock().unwrap(), ["hello"]);
    assert_eq!(steering_polls.load(Ordering::SeqCst), 1);
    assert_eq!(follow_up_polls.load(Ordering::SeqCst), 0);
    let (ids, context_roles) = callback.lock().unwrap().clone();
    assert_eq!(ids, ["tool-1"]);
    assert_eq!(context_roles, ["user", "assistant", "toolResult"]);
    assert_eq!(roles(&messages), ["user", "assistant", "toolResult"]);
    assert_eq!(
        events.iter().map(event_type).collect::<Vec<_>>(),
        [
            "agent_start",
            "turn_start",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "tool_execution_start",
            "tool_execution_end",
            "message_start",
            "message_end",
            "turn_end",
            "agent_end",
        ]
    );
}

#[tokio::test]
async fn stops_after_a_tool_batch_when_every_result_terminates() {
    let echo = tool("echo", |args| {
        Ok(AgentToolResult {
            terminate: true,
            ..echo_result("echoed: ", &args)
        })
    });
    let mut config = identity_config();
    let calls = mock_stream(&mut config, |_, _| {
        tool_calls(&[("tool-1", "echo", serde_json::json!({"value": "hello"}))])
    });
    let (events, messages) = collect(agent_loop(
        vec![user("echo something")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(roles(&messages), ["user", "assistant", "toolResult"]);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::TurnEnd { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn continues_after_parallel_tool_calls_when_not_all_results_terminate() {
    let echo = tool("echo", |args| {
        Ok(AgentToolResult {
            terminate: value_of(&args) == "first",
            ..echo_result("echoed: ", &args)
        })
    });
    let mut config = identity_config();
    config.tool_execution = ToolExecutionMode::Parallel;
    let calls = mock_stream(&mut config, first_and_second("echo"));
    let (_, messages) = collect(agent_loop(
        vec![user("echo both")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        roles(&messages),
        ["user", "assistant", "toolResult", "toolResult", "assistant"]
    );
}

#[tokio::test]
async fn after_tool_call_can_mark_a_batch_as_terminating() {
    let echo = tool("echo", |args| Ok(echo_result("echoed: ", &args)));
    let mut config = identity_config();
    config.after_tool_call = Some(Box::new(|_, _| {
        Ok(Some(AfterToolCallResult {
            terminate: Some(true),
            ..Default::default()
        }))
    }));
    let calls = mock_stream(&mut config, |_, _| {
        tool_calls(&[("tool-1", "echo", serde_json::json!({"value": "hello"}))])
    });
    collect(agent_loop(
        vec![user("echo something")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tool_updates_are_emitted_between_start_and_end() {
    let progress = AgentTool::new(
        "progress",
        "",
        serde_json::json!({"type": "object"}),
        Box::new(|_id, _args, _signal, on_update| {
            if let Some(update) = on_update {
                update(AgentToolResult {
                    content: vec![Content::text("half")],
                    details: serde_json::Value::Null,
                    terminate: false,
                });
            }
            Ok(AgentToolResult {
                content: vec![Content::text("all")],
                details: serde_json::Value::Null,
                terminate: false,
            })
        }),
    );
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[("tool-1", "progress", serde_json::json!({}))]),
        _ => text("done"),
    });
    let (events, _) = collect(agent_loop(
        vec![user("go")],
        context_with(vec![progress]),
        config,
    ))
    .await;
    let tool_events: Vec<_> = events
        .iter()
        .map(event_type)
        .filter(|t| t.starts_with("tool_execution"))
        .collect();
    assert_eq!(
        tool_events,
        [
            "tool_execution_start",
            "tool_execution_update",
            "tool_execution_end"
        ]
    );
}

#[tokio::test]
async fn blocked_and_unknown_tools_become_error_results() {
    let echo = tool("echo", |args| Ok(echo_result("echoed: ", &args)));
    let mut config = identity_config();
    config.before_tool_call = Some(Box::new(|ctx, _| {
        Ok(
            (ctx.tool_call.id == "tool-1").then_some(BeforeToolCallResult {
                block: true,
                reason: None,
            }),
        )
    }));
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[
            ("tool-1", "echo", serde_json::json!({"value": "a"})),
            ("tool-2", "missing", serde_json::json!({})),
        ]),
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(
        vec![user("go")],
        context_with(vec![echo]),
        config,
    ))
    .await;
    let results: Vec<(String, bool)> = messages
        .iter()
        .filter_map(|m| match m {
            AgentMessage::ToolResult(r) => Some((text_of(&r.content), r.is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [
            ("Tool execution was blocked".to_string(), true),
            ("Tool missing not found".to_string(), true)
        ]
    );
}

// ---------------------------------------------------------------------------
// agentLoopContinue with AgentMessage
// ---------------------------------------------------------------------------

#[tokio::test]
async fn continue_rejects_an_empty_context() {
    let err = agent_loop_continue(context_with(vec![]), identity_config())
        .err()
        .unwrap();
    assert_eq!(err.to_string(), "Cannot continue: no messages in context");
}

#[tokio::test]
async fn continue_rejects_an_assistant_tail() {
    let context = AgentContext::new(
        String::new(),
        vec![AgentMessage::Assistant(text("x"))],
        vec![],
    );
    let err = agent_loop_continue(context, identity_config())
        .err()
        .unwrap();
    assert_eq!(
        err.to_string(),
        "Cannot continue from message role: assistant"
    );
}

#[tokio::test]
async fn continue_does_not_emit_user_message_events() {
    let mut config = identity_config();
    mock_stream(&mut config, |_, _| text("Response"));
    let context = AgentContext::new("You are helpful.".into(), vec![user("Hello")], vec![]);
    let (events, messages) = collect(agent_loop_continue(context, config).unwrap()).await;
    assert_eq!(roles(&messages), ["assistant"]);
    let ends: Vec<&'static str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageEnd { message } => Some(message.role()),
            _ => None,
        })
        .collect();
    assert_eq!(ends, ["assistant"]);
}

#[tokio::test]
async fn continue_allows_custom_message_tail() {
    let mut config = AgentLoopConfig::new(create_model());
    config.convert_to_llm = Some(Box::new(|messages| {
        Ok(messages
            .into_iter()
            .filter_map(|m| match m {
                AgentMessage::Custom(c) => Some(Message::User(UserMessage {
                    content: c.content,
                    timestamp: c.timestamp,
                })),
                other => other.extract_message(),
            })
            .collect())
    }));
    mock_stream(&mut config, |_, _| text("Response to custom message"));
    let custom = AgentMessage::Custom(CustomMessage {
        custom_type: "hook".into(),
        content: vec![Content::text("Hook content")].into(),
        display: true,
        details: None,
        timestamp: 0,
    });
    let context = AgentContext::new("You are helpful.".into(), vec![custom], vec![]);
    let (_, messages) = collect(agent_loop_continue(context, config).unwrap()).await;
    assert_eq!(roles(&messages), ["assistant"]);
}

// ---------------------------------------------------------------------------
// Background tools
// ---------------------------------------------------------------------------

fn background_tool(
    name: &str,
    run: impl Fn(serde_json::Value) -> Result<AgentToolResult, BoxError> + Send + Sync + 'static,
) -> AgentTool {
    let mut t = tool(name, run);
    t.background = true;
    t
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_tools_do_not_block_and_deliver_a_follow_up_message() {
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let executed = Arc::new(AtomicBool::new(false));
    let (g, e) = (gate.clone(), executed.clone());
    let bg = background_tool("bg", move |args| {
        let (lock, cvar) = &*g;
        let guard = lock.lock().unwrap();
        let _ = cvar
            .wait_timeout_while(guard, Duration::from_secs(5), |open| !*open)
            .unwrap();
        e.store(true, Ordering::SeqCst);
        Ok(echo_result("bg-result: ", &args))
    });
    let mut config = identity_config();
    mock_stream(&mut config, move |n, _| match n {
        0 => tool_calls(&[("bg-1", "bg", serde_json::json!({"value": "hello"}))]),
        1 => {
            // Release the tool only after this non-blocking turn streamed.
            let gate = gate.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(10));
                *gate.0.lock().unwrap() = true;
                gate.1.notify_all();
            });
            text("still working")
        }
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;

    assert!(executed.load(Ordering::SeqCst));
    let placeholder = messages
        .iter()
        .find_map(|m| match m {
            AgentMessage::ToolResult(r) => Some(text_of(&r.content)),
            _ => None,
        })
        .unwrap();
    assert!(placeholder.contains("background"));
    let follow_up = messages
        .iter()
        .position(|m| matches!(m, AgentMessage::User(u) if text_of(&u.content.blocks()).contains("bg-result: hello")))
        .expect("the background result follow-up");
    let still_working = messages
        .iter()
        .position(
            |m| matches!(m, AgentMessage::Assistant(a) if text_of(&a.content) == "still working"),
        )
        .unwrap();
    assert!(follow_up > still_working);
}

/// What the background calls of one test wait on, opened by name.
#[derive(Clone, Default)]
struct Doors(Arc<(Mutex<HashSet<String>>, std::sync::Condvar)>);

impl Doors {
    fn open(&self, name: &str) {
        self.0 .0.lock().unwrap().insert(name.into());
        self.0 .1.notify_all();
    }

    fn wait(&self, name: &str) {
        let guard = self.0 .0.lock().unwrap();
        let _ = self
            .0
             .1
            .wait_timeout_while(guard, Duration::from_secs(5), |open| !open.contains(name))
            .unwrap();
    }
}

/// The background results each model request ended with, by their text.
fn results_told(context: &hoocode_ai_types::Context) -> Vec<String> {
    context
        .messages
        .iter()
        .rev()
        .take_while(|m| matches!(m, Message::User(_)))
        .filter_map(|m| match m {
            Message::User(u) => Some(text_of(&u.content.blocks())),
            _ => None,
        })
        .collect()
}

/// Calls started together are reported together: the model that only waits is
/// not woken for the first of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_of_one_message_arrive_in_one_turn() {
    let doors = Doors::default();
    let wait = doors.clone();
    let bg = background_tool("bg", move |args| {
        wait.wait(args["value"].as_str().unwrap());
        Ok(echo_result("bg-result: ", &args))
    });
    let mut config = identity_config();
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = told.clone();
    mock_stream(&mut config, move |n, context| match n {
        0 => tool_calls(&[
            ("bg-1", "bg", serde_json::json!({"value": "one"})),
            ("bg-2", "bg", serde_json::json!({"value": "two"})),
        ]),
        1 => {
            let doors = doors.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                doors.open("one");
                std::thread::sleep(Duration::from_millis(80));
                doors.open("two");
            });
            text("waiting")
        }
        _ => {
            tell.lock().unwrap().push(results_told(context).len());
            text("both are in")
        }
    });
    collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;
    assert_eq!(*told.lock().unwrap(), [2], "one report, with both results");
}

/// A failure does not wait for the rest of its batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_background_call_is_told_at_once() {
    let doors = Doors::default();
    let wait = doors.clone();
    let bg = background_tool("bg", move |args| {
        let name = args["value"].as_str().unwrap();
        if name == "broken" {
            return Err("it broke".into());
        }
        wait.wait(name);
        Ok(echo_result("bg-result: ", &args))
    });
    let mut config = identity_config();
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = told.clone();
    mock_stream(&mut config, move |n, context| match n {
        0 => tool_calls(&[
            ("bg-1", "bg", serde_json::json!({"value": "slow"})),
            ("bg-2", "bg", serde_json::json!({"value": "broken"})),
        ]),
        _ => {
            tell.lock().unwrap().push(results_told(context));
            doors.open("slow");
            text("noted")
        }
    });
    collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;
    let told: Vec<String> = told.lock().unwrap().iter().flatten().cloned().collect();
    let broken = told.iter().position(|t| t.contains("it broke")).unwrap();
    let slow = told.iter().position(|t| t.contains("slow")).unwrap();
    assert!(broken < slow, "{told:?}");
}

/// A result that the model collected itself gives it nothing to answer: its last
/// words stay last (2027-01-02, a report that came out as "already included").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_result_already_read_does_not_ask_for_more_words() {
    for late in [false, true] {
        let doors = Doors::default();
        let wait = doors.clone();
        let bg = background_tool("bg", move |args| {
            wait.wait("bg");
            let mut result = echo_result("bg-result: ", &args);
            result.details = serde_json::json!({ (ALREADY_READ): true });
            Ok(result)
        });
        let mut config = identity_config();
        let turns = Arc::new(Mutex::new(0));
        let count = turns.clone();
        mock_stream(&mut config, move |n, _| {
            *count.lock().unwrap() = n + 1;
            match n {
                0 => tool_calls(&[("bg-1", "bg", serde_json::json!({"value": "read"}))]),
                1 => {
                    let doors = doors.clone();
                    let open = std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(20));
                        doors.open("bg");
                    });
                    if !late {
                        open.join().unwrap();
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    text("the whole report")
                }
                _ => text("Already included above."),
            }
        });
        let (_, messages) =
            collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;
        assert_eq!(*turns.lock().unwrap(), 2, "late: {late}");
        assert!(
            matches!(final_message(&messages), Some(AgentMessage::Assistant(a)) if text_of(&a.content) == "the whole report"),
            "{messages:#?}"
        );
        // The result is kept: the chat and the next turn see that the run ended.
        assert!(messages.iter().any(
            |m| matches!(m, AgentMessage::User(u) if text_of(&u.content.blocks()).contains("bg-result: read"))
        ));
    }
}

/// What the user typed meanwhile is answered, also next to a result already read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_typed_beside_a_result_already_read_is_answered() {
    let bg = background_tool("bg", move |args| {
        let mut result = echo_result("bg-result: ", &args);
        result.details = serde_json::json!({ (ALREADY_READ): true });
        Ok(result)
    });
    let mut config = identity_config();
    let queue = Arc::new(Mutex::new(Vec::new()));
    let typed = queue.clone();
    config.get_steering_messages = Some(Box::new(move || {
        Ok(std::mem::take(&mut *queue.lock().unwrap()))
    }));
    mock_stream(&mut config, move |n, _| match n {
        0 => tool_calls(&[("bg-1", "bg", serde_json::json!({"value": "read"}))]),
        1 => {
            std::thread::sleep(Duration::from_millis(50));
            typed.lock().unwrap().push(user("and the tests?"));
            text("the whole report")
        }
        _ => text("the tests pass"),
    });
    let (_, messages) = collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;
    assert!(
        matches!(final_message(&messages), Some(AgentMessage::Assistant(a)) if text_of(&a.content) == "the tests pass"),
        "{messages:#?}"
    );
}

/// Stopping the reply ends the run and leaves the background call running: its
/// result reaches the next run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_the_reply_leaves_background_work_running() {
    let doors = Doors::default();
    let wait = doors.clone();
    let bg = background_tool("bg", move |args| {
        wait.wait("bg");
        Ok(echo_result("bg-result: ", &args))
    });
    let reply = AbortSignal::new();
    let background = AbortSignal::new();
    let mut config = identity_config();
    config.session_id = Some("stop-the-reply".into());
    config.signal = Some(reply.clone());
    config.background_signal = Some(background.clone());
    mock_stream(&mut config, move |n, _| match n {
        0 => tool_calls(&[("bg-1", "bg", serde_json::json!({"value": "late"}))]),
        _ => {
            let reply = reply.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                reply.abort();
            });
            text("waiting")
        }
    });
    let started = Instant::now();
    collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;
    assert!(started.elapsed() < Duration::from_secs(2), "the run ended");
    assert!(!background.aborted());

    doors.open("bg");
    std::thread::sleep(Duration::from_millis(100));
    let mut config = identity_config();
    config.session_id = Some("stop-the-reply".into());
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = told.clone();
    mock_stream(&mut config, move |_, context| {
        tell.lock().unwrap().extend(results_told(context));
        text("ok")
    });
    collect(agent_loop(
        vec![user("and now?")],
        context_with(vec![]),
        config,
    ))
    .await;
    let told = told.lock().unwrap();
    assert!(told.iter().any(|t| t.contains("late")), "{told:?}");
}

/// A user message queued while the loop idles on a background tool starts a
/// turn at once: the run does not wait for the background work (2026-10-31,
/// "the next prompt is queued while a subagent runs").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_message_does_not_wait_for_background_work() {
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let g = gate.clone();
    let bg = background_tool("bg", move |args| {
        let (lock, cvar) = &*g;
        let guard = lock.lock().unwrap();
        let _ = cvar
            .wait_timeout_while(guard, Duration::from_secs(10), |open| !*open)
            .unwrap();
        Ok(echo_result("bg-result: ", &args))
    });
    let mut config = identity_config();
    let queued = Arc::new(tokio::sync::Notify::new());
    config.message_queued = Some(queued.clone());
    let inbox = Arc::new(Mutex::new(Vec::<AgentMessage>::new()));
    let drain = inbox.clone();
    config.get_steering_messages = Some(Box::new(move || {
        Ok(std::mem::take(&mut *drain.lock().unwrap()))
    }));
    let replied_while_running = Arc::new(AtomicBool::new(false));
    let replied = replied_while_running.clone();
    let release = gate.clone();
    mock_stream(&mut config, move |n, context| match n {
        0 => tool_calls(&[("bg-1", "bg", serde_json::json!({"value": "hello"}))]),
        1 => {
            // The run now idles on the background tool. The user types.
            let (inbox, queued) = (inbox.clone(), queued.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                inbox.lock().unwrap().push(user("hi while it runs"));
                queued.notify_one();
            });
            text("dispatched")
        }
        2 => {
            let got_user = context.messages.iter().any(
                |m| matches!(m, Message::User(u) if text_of(&u.content.blocks()) == "hi while it runs"),
            );
            let bg_done = context.messages.iter().any(
                |m| matches!(m, Message::User(u) if text_of(&u.content.blocks()).contains("bg-result")),
            );
            replied.store(got_user && !bg_done, Ordering::SeqCst);
            // Only now let the background tool finish.
            *release.0.lock().unwrap() = true;
            release.1.notify_all();
            text("answered")
        }
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;

    assert!(
        replied_while_running.load(Ordering::SeqCst),
        "the queued message must be answered before the background tool settles"
    );
    assert!(messages.iter().any(
        |m| matches!(m, AgentMessage::User(u) if text_of(&u.content.blocks()).contains("bg-result: hello"))
    ));
}

/// A background tool's own placeholder answers its call, once per call and in
/// call order, ahead of the loop's hook; a tool that returns `None` gets the
/// loop's. The subagent bug of 2026-10-30: every Agent call was answered with
/// the same `Started "Agent"` line, so the model could not tell its runs apart.
#[tokio::test]
async fn a_tools_own_background_placeholder_names_each_call() {
    let mut named = background_tool("named", |args| Ok(echo_result("ran:", &args)));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let order = seen.clone();
    named.background_placeholder = Some(Arc::new(move |call| {
        order.lock().unwrap().push(call.id.clone());
        let value = call.arguments["value"].as_str().unwrap_or("");
        (value != "plain").then(|| format!("run {} for {value}", call.id))
    }));
    let mut config = identity_config();
    config.create_background_placeholder = Some(Box::new(|_| Some("loop hook".into())));
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[
            ("c-1", "named", serde_json::json!({"value": "auth"})),
            ("c-2", "named", serde_json::json!({"value": "db"})),
            ("c-3", "named", serde_json::json!({"value": "plain"})),
        ]),
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(
        vec![user("go")],
        context_with(vec![named]),
        config,
    ))
    .await;
    let placeholders: Vec<String> = messages
        .iter()
        .filter_map(|m| match m {
            AgentMessage::ToolResult(r) => Some(text_of(&r.content)),
            _ => None,
        })
        .collect();
    assert_eq!(
        placeholders,
        ["run c-1 for auth", "run c-2 for db", "loop hook"]
    );
    assert_eq!(*seen.lock().unwrap(), ["c-1", "c-2", "c-3"]);
}

/// `background: (toolCall) => boolean`: the per-call predicate decides, and
/// wins over the static flag.
#[tokio::test]
async fn a_background_predicate_decides_per_call() {
    let mut t = tool("maybe", |args| Ok(echo_result("ran:", &args)));
    t.background = true;
    t.background_when = Some(Arc::new(|call| call.arguments["value"] == "bg"));
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[
            ("c-1", "maybe", serde_json::json!({"value": "bg"})),
            ("c-2", "maybe", serde_json::json!({"value": "fg"})),
        ]),
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(vec![user("go")], context_with(vec![t]), config)).await;
    let results: Vec<String> = messages
        .iter()
        .filter_map(|m| match m {
            AgentMessage::ToolResult(r) => Some(text_of(&r.content)),
            _ => None,
        })
        .collect();
    assert!(results[0].contains("background"), "{results:?}");
    assert_eq!(results[1], "ran:fg");
}

#[tokio::test]
async fn foreground_and_background_results_keep_source_order() {
    let bg = background_tool("bg", |args| Ok(echo_result("bg:", &args)));
    let fg = tool("fg", |args| Ok(echo_result("fg:", &args)));
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[
            ("bg-1", "bg", serde_json::json!({"value": "B"})),
            ("fg-1", "fg", serde_json::json!({"value": "F"})),
        ]),
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(
        vec![user("go")],
        context_with(vec![bg, fg]),
        config,
    ))
    .await;
    let results: Vec<_> = messages
        .iter()
        .filter_map(|m| match m {
            AgentMessage::ToolResult(r) => Some((r.tool_call_id.clone(), text_of(&r.content))),
            _ => None,
        })
        .collect();
    assert_eq!(results[0].0, "bg-1");
    assert!(results[0].1.contains("background"));
    assert_eq!(results[1], ("fg-1".to_string(), "fg:F".to_string()));
}

fn finalized_outcome(call_id: &str, name: &str, body: &str, is_error: bool) -> FinalizedOutcome {
    FinalizedOutcome {
        tool_call: AgentToolCall {
            id: call_id.into(),
            name: name.into(),
            arguments: serde_json::json!({}),
            origin: hoocode_agent_types::ToolOrigin::BuiltIn,
        },
        result: AgentToolResult {
            content: vec![Content::text(body)],
            details: serde_json::json!({}),
            terminate: false,
        },
        is_error,
        duration: None,
    }
}

#[test]
fn background_result_header_names_the_runs_resume_label() {
    let finalized = finalized_outcome(
        "toolu_01Hx7",
        "Agent",
        "explore#4 (\"audit the db layer\") finished ● — Mapped it.\n\
         Read the full result with AgentOutput(\"explore#4\").\n\
         [model: anthropic/claude-haiku-5-5, effort high]\n\
         resume_task_id: explore#4",
        false,
    );
    let message = create_default_background_result_message(&finalized);
    match message {
        AgentMessage::User(user) => assert_eq!(
            text_of(&user.content.blocks()),
            "› ● explore#4  audit the db layer · done · haiku-5-5\n\
             \u{20}\u{20}toolu_01Hx7 · resume_task_id: explore#4 · full result below\n\
             explore#4 (\"audit the db layer\") finished ● — Mapped it.\n\
             Read the full result with AgentOutput(\"explore#4\").\n\
             [model: anthropic/claude-haiku-5-5, effort high]\n\
             resume_task_id: explore#4"
        ),
        other => panic!("a background result is a user message, got {other:?}"),
    }

    // A failed dispatch reads `failed` with the red mark, and a cancelled
    // one reads `cancelled`: the body's own verdict, not the error flag.
    let failed = finalized_outcome(
        "toolu_09zz",
        "Agent",
        "explore#1 failed ⊗ — provider timed out after 95s",
        true,
    );
    let message = create_default_background_result_message(&failed);
    match message {
        AgentMessage::User(user) => assert_eq!(
            text_of(&user.content.blocks()),
            "› ⊗ explore#1 · failed\n\
             \u{20}\u{20}toolu_09zz · resume_task_id: explore#1 · full result below\n\
             explore#1 failed ⊗ — provider timed out after 95s"
        ),
        other => panic!("a background result is a user message, got {other:?}"),
    }
    let cancelled = finalized_outcome(
        "toolu_0cxl",
        "Agent",
        "explore#3 (\"trace it\") cancelled ⊗ — cancelled before it started",
        true,
    );
    let message = create_default_background_result_message(&cancelled);
    match message {
        AgentMessage::User(user) => assert_eq!(
            text_of(&user.content.blocks()),
            "› ⊗ explore#3  trace it · cancelled\n\
             \u{20}\u{20}toolu_0cxl · resume_task_id: explore#3 · full result below\n\
             explore#3 (\"trace it\") cancelled ⊗ — cancelled before it started"
        ),
        other => panic!("a background result is a user message, got {other:?}"),
    }
}

#[test]
fn background_result_header_strips_quotes_around_the_description() {
    let finalized = finalized_outcome(
        "toolu_01Q",
        "Agent",
        "explore#7 (\"'quoted target'\") finished ● — Mapped it.",
        false,
    );
    let message = create_default_background_result_message(&finalized);
    match message {
        AgentMessage::User(user) => assert!(
            text_of(&user.content.blocks()).starts_with("› ● explore#7  quoted target · done\n"),
            "{}",
            text_of(&user.content.blocks())
        ),
        other => panic!("a background result is a user message, got {other:?}"),
    }
}

#[test]
fn background_result_header_falls_back_without_a_run_handle() {
    // Another background tool's body carries no `type#n` handle: the header
    // keeps its tool-and-call-id form.
    let finalized = finalized_outcome("bg-1", "bg", "bg-result: hello", false);
    let message = create_default_background_result_message(&finalized);
    match message {
        AgentMessage::User(user) => assert_eq!(
            text_of(&user.content.blocks()),
            "Background tool \"bg\" (id bg-1) finished:bg-result: hello"
        ),
        other => panic!("a background result is a user message, got {other:?}"),
    }
}

#[test]
fn every_injected_header_the_loop_writes_is_recognised() {
    let user_text_of = |message: AgentMessage| match message {
        AgentMessage::User(user) => text_of(&user.content.blocks()),
        other => panic!("not a user message: {other:?}"),
    };
    let glance = create_default_background_result_message(&finalized_outcome(
        "toolu_01Hx7",
        "Agent",
        "explore#4 (\"audit the db layer\") finished ● — Mapped it.\n\
         [model: anthropic/claude-haiku-5-5, effort high]\n\
         resume_task_id: explore#4",
        false,
    ));
    let failed_glance = create_default_background_result_message(&finalized_outcome(
        "toolu_09zz",
        "Agent",
        "explore#1 failed ⊗ — provider timed out after 95s",
        true,
    ));
    let fallback = create_default_background_result_message(&finalized_outcome(
        "bg-1",
        "bg",
        "bg-result: hello",
        false,
    ));
    let fallback_failed =
        create_default_background_result_message(&finalized_outcome("bg-2", "bg", "boom", true));
    let unexpected = background_result_message(
        &context_with(vec![]),
        &identity_config(),
        SettledBackgroundTask::Failed("task panicked".into()),
    );
    for message in [glance, failed_glance, fallback, fallback_failed, unexpected] {
        let text = user_text_of(message);
        assert!(
            hoocode_agent_types::is_injected_message(&text),
            "unrecognised injected message: {text}"
        );
    }
    // Typed text that only mentions the shapes is not injected.
    for text in [
        "Background tool \"bg\" is cool",
        "I saw A background tool failed unexpectedly: before",
        "run the tests",
    ] {
        assert!(!hoocode_agent_types::is_injected_message(text), "{text}");
    }
}

#[tokio::test]
async fn create_background_result_message_shapes_the_follow_up() {
    let bg = background_tool("bg", |args| Ok(echo_result("bg-result: ", &args)));
    let mut config = identity_config();
    config.create_background_result_message = Some(Box::new(|result| {
        AgentMessage::Custom(CustomMessage {
            custom_type: "backgroundTask".into(),
            content: result.result.content.into(),
            display: true,
            details: Some(serde_json::json!({"isError": result.is_error})),
            timestamp: ai_types::now_ms(),
        })
    }));
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[("bg-1", "bg", serde_json::json!({"value": "hi"}))]),
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;
    let custom = messages
        .iter()
        .find_map(|m| match m {
            AgentMessage::Custom(c) => Some(c),
            _ => None,
        })
        .expect("the custom background message");
    assert_eq!(custom.custom_type, "backgroundTask");
    assert_eq!(text_of(&custom.content.blocks()), "bg-result: hi");
    assert!(!messages.iter().any(
        |m| matches!(m, AgentMessage::User(u) if text_of(&u.content.blocks()).contains("bg-result"))
    ));
}

/// A background task still running when a run ends early (`stop` is Error or
/// Aborted) must not be dropped: the next run of the session delivers it
/// before its first model turn.
async fn background_result_reaches_the_next_run_after(label: &str, stop: StopReason) {
    let session = format!("persist-{label}");
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let g = gate.clone();
    let bg = background_tool("bg", move |args| {
        let (lock, cvar) = &*g;
        let guard = lock.lock().unwrap();
        let _ = cvar
            .wait_timeout_while(guard, Duration::from_secs(5), |open| !*open)
            .unwrap();
        Ok(echo_result("bg-result: ", &args))
    });

    // Run 1: start the background task, then the model stops early.
    let mut config = identity_config();
    config.session_id = Some(session.clone());
    mock_stream(&mut config, move |n, _| match n {
        0 => tool_calls(&[("bg-1", "bg", serde_json::json!({"value": "hello"}))]),
        _ => assistant(vec![Content::text("cut short")], stop),
    });
    let (_, first) = collect(agent_loop(vec![user("go")], context_with(vec![bg]), config)).await;
    assert!(matches!(
        first.last(),
        Some(AgentMessage::Assistant(a)) if a.stop_reason == stop
    ));
    // Work is still pending, so the run's end keeps the session entry.
    assert!(registry_has(&session));

    // The task settles after run 1 has ended.
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    let manager = BackgroundTaskManager::for_session(Some(&session), None);
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.work.lock().unwrap().inflight_count() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the background task settles");
    drop(manager);

    // Run 2: the next prompt, with run 1's history.
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = seen.clone();
    let mut config = identity_config();
    config.session_id = Some(session.clone());
    mock_stream(&mut config, move |_, context| {
        *sink.lock().unwrap() = context
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::User(u) => Some(text_of(&u.content.blocks())),
                _ => None,
            })
            .collect();
        text("ok")
    });
    let context = AgentContext::new(String::new(), first, vec![]);
    let (_, second) = collect(agent_loop(vec![user("next")], context, config)).await;

    let seen = seen.lock().unwrap();
    let delivered = |t: &String| t.contains("bg-result: hello");
    assert_eq!(seen.iter().filter(|t| delivered(t)).count(), 1, "{seen:?}");
    assert!(second
        .iter()
        .any(|m| matches!(m, AgentMessage::User(u) if delivered(&text_of(&u.content.blocks())))));
    // Delivered and idle: the run's end drops the entry.
    assert!(!registry_has(&session));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_result_after_an_error_reaches_the_next_run() {
    background_result_reaches_the_next_run_after("error", StopReason::Error).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_result_after_an_abort_reaches_the_next_run() {
    background_result_reaches_the_next_run_after("aborted", StopReason::Aborted).await;
}

/// Whether the process-wide session registry holds `session_id`.
fn registry_has(session_id: &str) -> bool {
    SESSION_BACKGROUND_TASKS
        .entries
        .lock()
        .unwrap()
        .map
        .contains_key(session_id)
}

fn registry_keeps(registry: &SessionRegistry, session_id: &str) -> bool {
    registry
        .entries
        .lock()
        .unwrap()
        .map
        .contains_key(session_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_session_entry_is_dropped_when_the_run_ends() {
    let session = "release-idle-run".to_string();
    let mut config = identity_config();
    config.session_id = Some(session.clone());
    mock_stream(&mut config, |_, _| text("done"));
    let _ = collect(agent_loop(vec![user("go")], context_with(vec![]), config)).await;
    assert!(!registry_has(&session));
}

#[test]
fn release_keeps_an_entry_with_work_or_another_holder() {
    let registry = SessionRegistry::default();
    let manager = registry.manager_for("s", 8);
    manager.work.lock().unwrap().results.push((
        (1, "bg".into()),
        SettledBackgroundTask::Failed("undelivered".into()),
    ));
    registry.release("s", &manager);
    assert!(registry_keeps(&registry, "s"), "undelivered result");

    let _ = manager.drain_results(Collect::All);
    let other = manager.clone();
    registry.release("s", &manager);
    assert!(registry_keeps(&registry, "s"), "another run holds it");

    drop(other);
    registry.release("s", &manager);
    assert!(!registry_keeps(&registry, "s"), "idle and unheld");
}

#[test]
fn registry_evicts_an_idle_entry_before_one_with_work() {
    let registry = SessionRegistry::default();
    // "work" is the older entry, so plain LRU would evict it first.
    let work = registry.manager_for("work", 2);
    work.work.lock().unwrap().results.push((
        (1, "bg".into()),
        SettledBackgroundTask::Failed("kept".into()),
    ));
    drop(work);
    drop(registry.manager_for("idle", 2));

    drop(registry.manager_for("third", 2));
    assert!(registry_keeps(&registry, "work"));
    assert!(!registry_keeps(&registry, "idle"));
    assert!(registry_keeps(&registry, "third"));
}

#[test]
fn registry_evicts_the_oldest_entry_with_work_when_all_are_unheld() {
    let registry = SessionRegistry::default();
    for id in ["old", "new"] {
        let manager = registry.manager_for(id, 2);
        manager
            .work
            .lock()
            .unwrap()
            .results
            .push(((1, "bg".into()), SettledBackgroundTask::Failed(id.into())));
    }
    drop(registry.manager_for("third", 2));
    assert!(!registry_keeps(&registry, "old"));
    assert!(registry_keeps(&registry, "new"));
    assert!(registry_keeps(&registry, "third"));
    assert_eq!(registry.entries.lock().unwrap().map.len(), 2);
}

#[test]
fn registry_never_evicts_an_entry_a_live_run_holds() {
    let registry = SessionRegistry::default();
    let a = registry.manager_for("a", 1);
    let b = registry.manager_for("b", 1);
    assert!(registry_keeps(&registry, "a"));
    assert!(registry_keeps(&registry, "b"));
    assert_eq!(registry.entries.lock().unwrap().map.len(), 2);
    drop((a, b));
}

// ---------------------------------------------------------------------------
// performance.maxParallelTools: at most N calls of a batch run at once
// ---------------------------------------------------------------------------

/// What a probe tool saw: calls inside `execute` right now, the most at once,
/// and the values in the order they started.
#[derive(Default)]
struct InFlight {
    now: AtomicUsize,
    max: AtomicUsize,
    started: Mutex<Vec<String>>,
}

/// A sync tool that records its start and holds for `hold(args)`. It reaches its
/// dispatch point right after starting, so `ordered_start` tools can proceed.
fn probe_tool(
    name: &str,
    probe: Arc<InFlight>,
    hold: impl Fn(&serde_json::Value) -> Duration + Send + Sync + 'static,
) -> AgentTool {
    tool(name, move |args| {
        let now = probe.now.fetch_add(1, Ordering::SeqCst) + 1;
        probe.max.fetch_max(now, Ordering::SeqCst);
        probe.started.lock().unwrap().push(value_of(&args));
        hoocode_agent_types::dispatch::dispatch_point();
        std::thread::sleep(hold(&args));
        probe.now.fetch_sub(1, Ordering::SeqCst);
        Ok(echo_result("done: ", &args))
    })
}

/// Turn 0 calls `name` `n` times with values "v0".."v{n-1}" (ids "tool-0"..);
/// turn 1 says done.
fn batch_of(
    name: &'static str,
    n: usize,
) -> impl Fn(usize, &ai_types::Context) -> AssistantMessage + Send + Sync + 'static {
    move |turn, _| {
        if turn > 0 {
            return text("done");
        }
        let ids: Vec<String> = (0..n).map(|i| format!("tool-{i}")).collect();
        let values: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
        let calls: Vec<(&str, &str, serde_json::Value)> = (0..n)
            .map(|i| {
                (
                    ids[i].as_str(),
                    name,
                    serde_json::json!({"value": values[i]}),
                )
            })
            .collect();
        tool_calls(&calls)
    }
}

fn end_ids(events: &[AgentEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect()
}

fn result_ids(events: &[AgentEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageEnd {
                message: AgentMessage::ToolResult(r),
            } => Some(r.tool_call_id.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_cap_of_two_never_runs_more_than_two_calls_at_once() {
    let probe = Arc::new(InFlight::default());
    let slow = probe_tool("probe", probe.clone(), |_| Duration::from_millis(100));
    let mut config = identity_config();
    config.tool_execution = ToolExecutionMode::Parallel;
    config.max_parallel_tools = 2;
    mock_stream(&mut config, batch_of("probe", 5));
    let (events, _) = collect(agent_loop(
        vec![user("run five")],
        context_with(vec![slow]),
        config,
    ))
    .await;

    assert_eq!(
        probe.max.load(Ordering::SeqCst),
        2,
        "two calls overlap, never three"
    );
    assert_eq!(probe.started.lock().unwrap().len(), 5, "every call ran");
    assert_eq!(
        result_ids(&events),
        ["tool-0", "tool-1", "tool-2", "tool-3", "tool-4"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_cap_of_one_runs_the_batch_strictly_in_order() {
    let probe = Arc::new(InFlight::default());
    let quick = probe_tool("probe", probe.clone(), |_| Duration::from_millis(10));
    let mut config = identity_config();
    config.tool_execution = ToolExecutionMode::Parallel;
    config.max_parallel_tools = 1;
    mock_stream(&mut config, batch_of("probe", 5));
    let (events, _) = collect(agent_loop(
        vec![user("run five")],
        context_with(vec![quick]),
        config,
    ))
    .await;

    assert_eq!(probe.max.load(Ordering::SeqCst), 1);
    assert_eq!(
        *probe.started.lock().unwrap(),
        ["v0", "v1", "v2", "v3", "v4"]
    );
    assert_eq!(
        end_ids(&events),
        ["tool-0", "tool-1", "tool-2", "tool-3", "tool-4"]
    );
    assert_eq!(
        result_ids(&events),
        ["tool-0", "tool-1", "tool-2", "tool-3", "tool-4"]
    );
}

/// With a cap of 2, a slot frees as each call settles and the next call in order
/// takes it. Ends come in completion order, results in call order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_cap_refills_slots_in_order_and_keeps_result_order() {
    let probe = Arc::new(InFlight::default());
    let varied = probe_tool("probe", probe.clone(), |args| {
        if value_of(args) == "v0" {
            Duration::from_millis(1000)
        } else {
            Duration::from_millis(20)
        }
    });
    let mut config = identity_config();
    config.tool_execution = ToolExecutionMode::Parallel;
    config.max_parallel_tools = 2;
    mock_stream(&mut config, batch_of("probe", 5));
    let (events, _) = collect(agent_loop(
        vec![user("run five")],
        context_with(vec![varied]),
        config,
    ))
    .await;

    // Slots are taken in call order, but v0 and v1 take the two free slots at once
    // and each body runs on its own blocking thread, so which body records its start
    // first is up to the OS scheduler (macOS CI saw v1 first). The refill order is
    // what the cap promises: v0 holds its slot throughout, so the other slot passes
    // v1 -> v2 -> v3 -> v4, and each of those is admitted only after the one before
    // it settled.
    let started = probe.started.lock().unwrap().clone();
    let mut sorted = started.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        ["v0", "v1", "v2", "v3", "v4"],
        "every call ran once"
    );
    let refills: Vec<&str> = started
        .iter()
        .map(String::as_str)
        .filter(|v| *v != "v0")
        .collect();
    assert_eq!(
        refills,
        ["v1", "v2", "v3", "v4"],
        "the freed slot is refilled in call order"
    );
    assert_eq!(
        end_ids(&events),
        ["tool-1", "tool-2", "tool-3", "tool-4", "tool-0"],
        "ends come in completion order"
    );
    assert_eq!(
        result_ids(&events),
        ["tool-0", "tool-1", "tool-2", "tool-3", "tool-4"],
        "results come in call order"
    );
}

/// `ordered_start` calls under a small cap must still finish: a call holds its
/// slot before it takes its turn, so the calls it waits for are already running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_cap_with_ordered_start_tools_does_not_deadlock() {
    for cap in [1, 2, 3] {
        let probe = Arc::new(InFlight::default());
        let mut ordered = probe_tool("probe", probe.clone(), |_| Duration::from_millis(30));
        ordered.ordered_start = true;
        let mut config = identity_config();
        config.tool_execution = ToolExecutionMode::Parallel;
        config.max_parallel_tools = cap;
        mock_stream(&mut config, batch_of("probe", 6));
        let (events, _) = tokio::time::timeout(
            Duration::from_secs(20),
            collect(agent_loop(
                vec![user("run six")],
                context_with(vec![ordered]),
                config,
            )),
        )
        .await
        .unwrap_or_else(|_| panic!("cap {cap}: the batch deadlocked"));

        assert_eq!(
            *probe.started.lock().unwrap(),
            ["v0", "v1", "v2", "v3", "v4", "v5"],
            "cap {cap}: ordered calls start in call order"
        );
        assert_eq!(
            result_ids(&events),
            ["tool-0", "tool-1", "tool-2", "tool-3", "tool-4", "tool-5"],
            "cap {cap}"
        );
    }
}

/// Each tool result message records how long its call ran, so a transcript
/// rebuilt in the same session can show the duration the live path showed.
#[tokio::test]
async fn tool_result_messages_store_the_call_duration() {
    let slow = tool("slow", |_args| {
        std::thread::sleep(Duration::from_millis(60));
        Ok(echo_result("slow: ", &serde_json::json!({"value": "x"})))
    });
    let mut config = identity_config();
    mock_stream(&mut config, |n, _| match n {
        0 => tool_calls(&[("tool-1", "slow", serde_json::json!({"value": "x"}))]),
        _ => text("done"),
    });
    let (_, messages) = collect(agent_loop(
        vec![user("run it")],
        context_with(vec![slow]),
        config,
    ))
    .await;

    let ms = messages
        .iter()
        .find_map(|m| match m {
            AgentMessage::ToolResult(r) => r.duration_ms,
            _ => None,
        })
        .expect("a tool result message with a duration");
    assert!(ms >= 50, "duration {ms} ms should cover the 60 ms run");
}

#[test]
fn background_result_header_reads_the_old_marks_of_saved_sessions() {
    // Sessions saved before 2026-12-13 carry `✓` `✗` `⊘`; the header still
    // uses the shared set's marks for them.
    for (body, head) in [
        (
            "explore#4 finished ✓ — Mapped it.",
            "› ● explore#4 · done\n",
        ),
        ("explore#1 failed ✗ — boom", "› ⊗ explore#1 · failed\n"),
        (
            "explore#3 cancelled ⊘ — stopped",
            "› ⊗ explore#3 · cancelled\n",
        ),
    ] {
        let finalized = finalized_outcome("toolu_01Q", "Agent", body, false);
        match create_default_background_result_message(&finalized) {
            AgentMessage::User(user) => {
                let text = text_of(&user.content.blocks());
                assert!(text.starts_with(head), "{text}");
            }
            other => panic!("a background result is a user message, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Preflight (the Image tool's checks before the permission gate)
// ---------------------------------------------------------------------------

/// A preflight that adds what the Image tool adds: the model and an absolute source.
fn adds_model() -> PreflightFn {
    Arc::new(|mut args: serde_json::Value| {
        args["model"] = serde_json::json!("openai/gpt-image-1");
        args["source_image"] = serde_json::json!("/abs/images/img-1.png");
        Ok(args)
    })
}

/// A preflight that refuses every call with `message`.
fn refuses(message: &'static str) -> PreflightFn {
    Arc::new(move |_| Err(message.to_string()))
}

/// A gate that records the arguments it is asked about and grants every call.
#[derive(Default)]
struct RecordingGate {
    asked: Mutex<Vec<serde_json::Value>>,
}

impl PermissionGate for RecordingGate {
    fn request(&self, tool_call: &AgentToolCall) -> PermissionDecision {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tool_call.arguments.clone());
        PermissionDecision::Grant
    }
}

/// An Image-like tool that records the arguments it runs with, under `preflight`.
fn image_tool(seen: Arc<Mutex<Vec<serde_json::Value>>>, preflight: PreflightFn) -> AgentTool {
    let mut image = tool("image", move |args| {
        seen.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(args.clone());
        Ok(echo_result("ran: ", &args))
    });
    image.preflight = Some(preflight);
    image
}

/// The (text, is_error) of every tool result message, in order.
fn tool_results(messages: &[AgentMessage]) -> Vec<(String, bool)> {
    messages
        .iter()
        .filter_map(|m| match m {
            AgentMessage::ToolResult(r) => Some((text_of(&r.content), r.is_error)),
            _ => None,
        })
        .collect()
}

/// The arguments of the first tool call the assistant message recorded.
fn recorded_args(messages: &[AgentMessage]) -> serde_json::Value {
    messages
        .iter()
        .find_map(|m| match m {
            AgentMessage::Assistant(a) => a.content.iter().find_map(|c| match c {
                Content::ToolCall(call) => Some(call.arguments.clone()),
                _ => None,
            }),
            _ => None,
        })
        .expect("the assistant recorded a tool call")
}

/// The arguments the loop announced for the tool call.
fn announced_args(events: &[AgentEvent]) -> serde_json::Value {
    events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolExecutionStart { args, .. } => Some(args.clone()),
            _ => None,
        })
        .expect("the loop announced the tool call")
}

/// One model turn calling `image` with `{"value": "a fox"}`, then a final text turn.
fn one_image_call(config: &mut AgentLoopConfig) {
    mock_stream(config, |n, _| match n {
        0 => tool_calls(&[("img-1", "image", serde_json::json!({"value": "a fox"}))]),
        _ => text("done"),
    });
}

#[tokio::test]
async fn a_preflight_refusal_asks_nobody_and_runs_nothing() {
    for mode in [ToolExecutionMode::Parallel, ToolExecutionMode::Sequential] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let image = image_tool(seen.clone(), refuses("Image needs a prompt."));
        let gate = Arc::new(RecordingGate::default());
        let mut config = identity_config();
        config.tool_execution = mode.clone();
        config.permission_gate = Some(gate.clone());
        one_image_call(&mut config);
        let (events, messages) = collect(agent_loop(
            vec![user("go")],
            context_with(vec![image]),
            config,
        ))
        .await;

        assert!(gate.asked.lock().unwrap().is_empty(), "{mode:?}: no gate");
        assert!(seen.lock().unwrap().is_empty(), "{mode:?}: nothing ran");
        assert_eq!(
            tool_results(&messages),
            [("Image needs a prompt.".to_string(), true)],
            "{mode:?}: the refusal reaches the model"
        );
        assert_eq!(
            announced_args(&events),
            serde_json::json!({"value": "a fox"}),
            "{mode:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_preflight_refusal_asks_nobody_and_runs_nothing() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut image = image_tool(seen.clone(), refuses("Image needs a prompt."));
    image.background = true;
    let gate = Arc::new(RecordingGate::default());
    let mut config = identity_config();
    config.permission_gate = Some(gate.clone());
    one_image_call(&mut config);
    let (_, messages) = collect(agent_loop(
        vec![user("go")],
        context_with(vec![image]),
        config,
    ))
    .await;

    assert!(gate.asked.lock().unwrap().is_empty());
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(
        tool_results(&messages),
        [("Image needs a prompt.".to_string(), true)]
    );
}

#[tokio::test]
async fn the_gate_and_execute_see_the_preflighted_args_and_the_transcript_keeps_the_call() {
    for mode in [ToolExecutionMode::Parallel, ToolExecutionMode::Sequential] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let image = image_tool(seen.clone(), adds_model());
        let gate = Arc::new(RecordingGate::default());
        let mut config = identity_config();
        config.tool_execution = mode.clone();
        config.permission_gate = Some(gate.clone());
        one_image_call(&mut config);
        let (events, messages) = collect(agent_loop(
            vec![user("go")],
            context_with(vec![image]),
            config,
        ))
        .await;

        let checked = serde_json::json!({
            "value": "a fox",
            "model": "openai/gpt-image-1",
            "source_image": "/abs/images/img-1.png",
        });
        assert_eq!(
            *gate.asked.lock().unwrap(),
            std::slice::from_ref(&checked),
            "{mode:?}"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            [checked],
            "{mode:?}: execute runs them"
        );
        assert_eq!(
            tool_results(&messages),
            [("ran: a fox".to_string(), false)],
            "{mode:?}"
        );
        // The transcript keeps the call as the model wrote it.
        let as_written = serde_json::json!({"value": "a fox"});
        assert_eq!(recorded_args(&messages), as_written, "{mode:?}");
        assert_eq!(announced_args(&events), as_written, "{mode:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_call_places_runs_and_gates_with_the_preflighted_args() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let placed = Arc::new(Mutex::new(Vec::new()));
    let mut image = image_tool(seen.clone(), adds_model());
    image.background = true;
    let placed_seen = placed.clone();
    image.background_placeholder = Some(Arc::new(move |call| {
        placed_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(call.arguments.clone());
        Some("Image started.".to_string())
    }));
    let gate = Arc::new(RecordingGate::default());
    let mut config = identity_config();
    config.permission_gate = Some(gate.clone());
    one_image_call(&mut config);
    let (events, messages) = collect(agent_loop(
        vec![user("go")],
        context_with(vec![image]),
        config,
    ))
    .await;

    let checked = serde_json::json!({
        "value": "a fox",
        "model": "openai/gpt-image-1",
        "source_image": "/abs/images/img-1.png",
    });
    assert_eq!(*gate.asked.lock().unwrap(), std::slice::from_ref(&checked));
    assert_eq!(
        *placed.lock().unwrap(),
        std::slice::from_ref(&checked),
        "the placeholder"
    );
    assert_eq!(*seen.lock().unwrap(), [checked], "execute");
    assert_eq!(
        tool_results(&messages),
        [("Image started.".to_string(), false)],
        "the placeholder answers the call"
    );
    // The result arrives later as a follow-up message.
    let follow_up = messages.iter().any(|m| {
        matches!(m, AgentMessage::User(u) if text_of(&u.content.blocks()).contains("ran: a fox"))
    });
    assert!(follow_up, "the background result follows");
    let as_written = serde_json::json!({"value": "a fox"});
    assert_eq!(recorded_args(&messages), as_written);
    assert_eq!(announced_args(&events), as_written);
}

/// Esc while a preflight runs: no card opens and nothing runs.
#[tokio::test]
async fn an_abort_during_preflight_asks_nobody() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let signal = AbortSignal::new();
    let stopper = signal.clone();
    let preflight: PreflightFn = Arc::new(move |args| {
        stopper.abort();
        Ok(args)
    });
    let image = image_tool(seen.clone(), preflight);
    let gate = Arc::new(RecordingGate::default());
    let mut config = identity_config();
    config.permission_gate = Some(gate.clone());
    config.signal = Some(signal);
    one_image_call(&mut config);
    let _ = collect(agent_loop(
        vec![user("go")],
        context_with(vec![image]),
        config,
    ))
    .await;
    assert!(gate.asked.lock().unwrap().is_empty());
    assert!(seen.lock().unwrap().is_empty());
}
