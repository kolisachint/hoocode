//! Agent loop that works with `AgentMessage` throughout and converts to LLM
//! `Message`s only at the provider call.
//!
//! Rust-specific design choices, all invisible in the event sequence:
//! - Hooks are synchronous closures; tools keep a synchronous `execute`, run
//!   on tokio's blocking pool, and stream `onUpdate` results through a channel.
//! - `beforeToolCall` gets `&mut` context and may rewrite `args` in place.
//! - A background tool's `afterToolCall` hook and result message run when the
//!   loop collects the result (the next turn boundary), not the instant the
//!   tool settles, because the detached task cannot borrow the config.
//! - Tool-argument validation (`validateToolArguments`) is not implemented;
//!   prepared arguments pass through unchanged.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;
use hoocode_agent_types::*;
use hoocode_ai_stream::EventStream;
use hoocode_ai_types::{
    self as ai_types, AbortSignal, AssistantMessage, AssistantMessageEvent, Content, Message,
    SimpleStreamOptions, StopReason, ThinkingLevel, ToolResultMessage, UserMessage,
};
use hoocode_runtime::ParallelToolLimit;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Callback type for emitting agent events.
pub type AgentEventSink = Box<dyn FnMut(AgentEvent) + Send>;

/// The stream returned by [`agent_loop`]: events, then the run's new messages.
pub type AgentEventStream = EventStream<AgentEvent, Vec<AgentMessage>>;

// ---------------------------------------------------------------------------
// Default convert_to_llm
// ---------------------------------------------------------------------------

/// `defaultConvertToLlm()` in agent.ts: keep user/assistant/toolResult only.
pub fn default_convert_to_llm(messages: Vec<AgentMessage>) -> Result<Vec<Message>, BoxError> {
    Ok(messages
        .into_iter()
        .filter_map(|msg| msg.extract_message())
        .collect())
}

// ---------------------------------------------------------------------------
// agentLoop / agentLoopContinue
// ---------------------------------------------------------------------------

fn create_agent_stream() -> AgentEventStream {
    EventStream::new(
        |event: &AgentEvent| matches!(event, AgentEvent::AgentEnd { .. }),
        |event: &AgentEvent| match event {
            AgentEvent::AgentEnd { messages } => messages.clone(),
            _ => Vec::new(),
        },
    )
}

/// `agentLoop()`: run with new prompts on the current tokio runtime and return
/// the event stream. Must be called inside a runtime.
pub fn agent_loop(
    prompts: Vec<AgentMessage>,
    context: AgentContext,
    config: AgentLoopConfig,
) -> AgentEventStream {
    let stream = create_agent_stream();
    let sink = stream.clone();
    let done = stream.clone();
    tokio::spawn(async move {
        let mut emit: AgentEventSink = Box::new(move |event| sink.push(event));
        let result = run_agent_loop(prompts, context, &config, &mut emit).await;
        // A failed run never resolves the TypeScript stream; end it so readers stop.
        done.end(result.ok());
    });
    stream
}

/// `agentLoopContinue()`: continue from `context` without a new message. The
/// last message must not be an assistant message.
pub fn agent_loop_continue(
    context: AgentContext,
    config: AgentLoopConfig,
) -> Result<AgentEventStream, BoxError> {
    check_continuable(&context)?;
    let stream = create_agent_stream();
    let sink = stream.clone();
    let done = stream.clone();
    tokio::spawn(async move {
        let mut context = context;
        let mut emit: AgentEventSink = Box::new(move |event| sink.push(event));
        let result = run_agent_loop_continue(&mut context, &config, &mut emit).await;
        done.end(result.ok());
    });
    Ok(stream)
}

fn check_continuable(context: &AgentContext) -> Result<(), BoxError> {
    match context.messages.last() {
        None => Err("Cannot continue: no messages in context".into()),
        Some(AgentMessage::Assistant(_)) => {
            Err("Cannot continue from message role: assistant".into())
        }
        Some(_) => Ok(()),
    }
}

/// `runAgentLoop()`: returns the run's new messages (the prompts first).
pub async fn run_agent_loop(
    prompts: Vec<AgentMessage>,
    mut context: AgentContext,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
) -> Result<Vec<AgentMessage>, BoxError> {
    let mut new_messages = prompts.clone();
    context.messages.extend(prompts.iter().cloned());

    emit(AgentEvent::AgentStart);
    emit(AgentEvent::TurnStart);
    for prompt in &prompts {
        emit(AgentEvent::MessageStart {
            message: prompt.clone(),
        });
        emit(AgentEvent::MessageEnd {
            message: prompt.clone(),
        });
    }

    run_loop(&mut context, &mut new_messages, config, emit).await?;
    Ok(new_messages)
}

/// `runAgentLoopContinue()`: appends to `context.messages` in place (the
/// TypeScript context copy shares its message array with the caller).
pub async fn run_agent_loop_continue(
    context: &mut AgentContext,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
) -> Result<Vec<AgentMessage>, BoxError> {
    check_continuable(context)?;
    let mut new_messages = Vec::new();
    emit(AgentEvent::AgentStart);
    emit(AgentEvent::TurnStart);
    run_loop(context, &mut new_messages, config, emit).await?;
    Ok(new_messages)
}

// ---------------------------------------------------------------------------
// runLoop
// ---------------------------------------------------------------------------

/// Model and reasoning for the next request (`prepareNextTurn` may change them).
struct TurnSettings {
    model: ai_types::Model,
    reasoning: Option<ThinkingLevel>,
}

async fn run_loop(
    context: &mut AgentContext,
    new_messages: &mut Vec<AgentMessage>,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
) -> Result<(), BoxError> {
    let background = BackgroundTaskManager::for_session(
        config.session_id.as_deref(),
        config.on_background_task_count_change.clone(),
    );
    let result = run_loop_with_background(context, new_messages, config, emit, &background).await;
    // Every exit path ends here, so an idle session entry is dropped at run end.
    if let Some(session_id) = config.session_id.as_deref() {
        SESSION_BACKGROUND_TASKS.release(session_id, &background);
    }
    result?;
    // AgentEnd completes the event stream, so it is emitted only after the
    // release: a consumer that sees the run end finds the entry already dropped.
    emit(AgentEvent::AgentEnd {
        messages: new_messages.clone(),
    });
    Ok(())
}

async fn run_loop_with_background(
    context: &mut AgentContext,
    new_messages: &mut Vec<AgentMessage>,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
    background: &BackgroundTaskManager,
) -> Result<(), BoxError> {
    let mut settings = TurnSettings {
        model: config.model.clone(),
        reasoning: config.reasoning.clone(),
    };
    let mut first_turn = true;

    // Steering typed while waiting for the run to start. Completions that
    // arrived after the previous run ended are delivered here, first.
    let Collected {
        messages: mut pending,
        mut wakes,
    } = collect_pending_messages(context, config, background, Collect::All)?;

    loop {
        let mut has_more_tool_calls = true;

        while has_more_tool_calls || !pending.is_empty() || background.has_work() {
            // The model has said its last words and has read all of this: a turn
            // for it would end in "already included", and that would stand as
            // the answer.
            if !has_more_tool_calls && !pending.is_empty() && !wakes {
                deliver(&mut pending, context, new_messages, emit);
                continue;
            }
            // Nothing to act on, but background work is in flight: wait for
            // it, or for the user. A steering or follow-up message queued
            // meanwhile starts the next turn at once; the background work
            // keeps running and its result arrives later.
            if !has_more_tool_calls && pending.is_empty() {
                // The reply was stopped and the background work was not: the run ends,
                // and the results wait for the next one.
                if reply_only_abort(config) {
                    return Ok(());
                }
                wait_for_background_or_message(config, background).await;
                Collected {
                    messages: pending,
                    wakes,
                } = collect_pending_messages(context, config, background, Collect::Ready)?;
                if pending.is_empty() {
                    if let Some(get) = &config.get_follow_up_messages {
                        pending = get()?;
                        wakes = true;
                    }
                }
                if pending.is_empty() || !wakes {
                    continue;
                }
            }

            if !first_turn {
                emit(AgentEvent::TurnStart);
            } else {
                first_turn = false;
            }

            deliver(&mut pending, context, new_messages, emit);

            let message = stream_assistant_response(context, config, &settings, emit).await?;
            new_messages.push(AgentMessage::Assistant(message.clone()));

            if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
                emit(AgentEvent::TurnEnd {
                    message,
                    tool_results: vec![],
                });
                return Ok(());
            }

            let has_tool_calls = message
                .content
                .iter()
                .any(|c| matches!(c, Content::ToolCall(_)));
            let mut tool_results = Vec::new();
            has_more_tool_calls = false;
            if has_tool_calls {
                let batch = execute_tool_calls(context, &message, config, emit, background).await;
                has_more_tool_calls = !batch.terminate;
                for result in &batch.messages {
                    context
                        .messages
                        .push(AgentMessage::ToolResult(result.clone()));
                    new_messages.push(AgentMessage::ToolResult(result.clone()));
                }
                tool_results = batch.messages;
            }

            emit(AgentEvent::TurnEnd {
                message: message.clone(),
                tool_results: tool_results.clone(),
            });

            let turn = ShouldStopAfterTurnContext {
                message: message.clone(),
                tool_results: tool_results.clone(),
                context: context.clone(),
                new_messages: new_messages.clone(),
            };
            if let Some(prepare) = &config.prepare_next_turn {
                if let Some(update) = prepare(turn.clone())? {
                    if let Some(next) = update.context {
                        *context = next;
                    }
                    if let Some(model) = update.model {
                        settings.model = model;
                    }
                    match update.thinking_level {
                        None => {}
                        Some(ThinkingLevel::Off) => settings.reasoning = None,
                        Some(level) => settings.reasoning = Some(level),
                    }
                }
            }

            if let Some(should_stop) = &config.should_stop_after_turn {
                let turn = ShouldStopAfterTurnContext {
                    context: context.clone(),
                    ..turn
                };
                if should_stop(turn)? {
                    return Ok(());
                }
            }

            // A model that is about to answer takes what has settled. One that is
            // done talking is only woken for a whole batch, so it reports once.
            let collect = if has_more_tool_calls {
                Collect::All
            } else {
                Collect::Ready
            };
            Collected {
                messages: pending,
                wakes,
            } = collect_pending_messages(context, config, background, collect)?;
        }

        // The agent would stop here; queued follow-ups start another round.
        let follow_ups = match &config.get_follow_up_messages {
            Some(get) => get()?,
            None => Vec::new(),
        };
        if !follow_ups.is_empty() {
            pending = follow_ups;
            wakes = true;
            continue;
        }
        break;
    }

    Ok(())
}

/// The reply was stopped while the background work runs on under its own signal.
/// When both are aborted the background calls settle at once, and the run ends as
/// any aborted one does.
fn reply_only_abort(config: &AgentLoopConfig) -> bool {
    is_aborted(config)
        && config
            .background_signal
            .as_ref()
            .is_some_and(|signal| !signal.aborted())
}

/// Resolves when background results are ready ([`BackgroundTaskManager::wait_for_ready`]),
/// when a message is queued (`message_queued`), or when the reply alone is stopped.
async fn wait_for_background_or_message(
    config: &AgentLoopConfig,
    background: &BackgroundTaskManager,
) {
    let queued = async {
        match &config.message_queued {
            Some(queued) => queued.notified().await,
            None => std::future::pending().await,
        }
    };
    let stopped = async {
        match (&config.signal, &config.background_signal) {
            (Some(signal), Some(_)) => {
                signal.cancelled().await;
                if !reply_only_abort(config) {
                    // Everything was stopped: the background calls settle on their own.
                    std::future::pending::<()>().await;
                }
            }
            _ => std::future::pending().await,
        }
    };
    let tell = |waits: bool| {
        if let Some(on_wait) = &config.on_background_wait {
            on_wait(waits);
        }
    };
    tell(true);
    tokio::select! {
        _ = background.wait_for_ready() => {}
        _ = queued => {}
        _ = stopped => {}
    }
    tell(false);
}

/// Puts messages that no model wrote into the conversation.
fn deliver(
    pending: &mut Vec<AgentMessage>,
    context: &mut AgentContext,
    new_messages: &mut Vec<AgentMessage>,
    emit: &mut AgentEventSink,
) {
    for message in std::mem::take(pending) {
        emit(AgentEvent::MessageStart {
            message: message.clone(),
        });
        emit(AgentEvent::MessageEnd {
            message: message.clone(),
        });
        context.messages.push(message.clone());
        new_messages.push(message);
    }
}

/// Messages for the next turn, and whether they are a reason for one.
struct Collected {
    messages: Vec<AgentMessage>,
    /// False when all of them are background results that the model has read.
    wakes: bool,
}

/// Which settled background results to take.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Collect {
    /// Every one that has settled.
    All,
    /// Those whose batch has ended, and every one once a call has failed.
    Ready,
}

/// Finished background results first, then app-provided steering messages.
fn collect_pending_messages(
    context: &AgentContext,
    config: &AgentLoopConfig,
    background: &BackgroundTaskManager,
    collect: Collect,
) -> Result<Collected, BoxError> {
    let settled = background.drain_results(collect);
    let mut wakes = settled.iter().any(|result| !result.is_already_read());
    let mut messages: Vec<AgentMessage> = settled
        .into_iter()
        .map(|settled| background_result_message(context, config, settled))
        .collect();
    if let Some(get) = &config.get_steering_messages {
        let typed = get()?;
        wakes |= !typed.is_empty();
        messages.extend(typed);
    }
    Ok(Collected { messages, wakes })
}

// ---------------------------------------------------------------------------
// streamAssistantResponse
// ---------------------------------------------------------------------------

async fn stream_assistant_response(
    context: &mut AgentContext,
    config: &AgentLoopConfig,
    settings: &TurnSettings,
    emit: &mut AgentEventSink,
) -> Result<AssistantMessage, BoxError> {
    let signal = config.signal.clone();
    let messages = match &config.transform_context {
        Some(transform) => transform(context.messages.clone(), signal.clone())?,
        None => context.messages.clone(),
    };
    let llm_messages = match &config.convert_to_llm {
        Some(convert) => convert(messages)?,
        None => default_convert_to_llm(messages)?,
    };
    let llm_context = ai_types::Context::new(
        context.system_prompt.clone(),
        llm_messages,
        context
            .tools
            .iter()
            .map(|t| ai_types::Tool {
                defer_loading: None,
                name: t.name.clone(),
                description: t.description.clone(),
                parameters: t.parameters.clone(),
            })
            .collect(),
    );

    // Resolve the key per request (tokens can expire); empty falls back.
    let resolved_api_key = match &config.get_api_key {
        Some(get) => get(settings.model.provider.clone())?,
        None => None,
    }
    .filter(|k| !k.is_empty())
    .or_else(|| config.api_key.clone());

    let options = SimpleStreamOptions {
        signal,
        api_key: resolved_api_key,
        session_id: config.session_id.clone(),
        max_retry_delay_ms: config.max_retry_delay_ms,
        reasoning: settings.reasoning.clone(),
        thinking_budgets: config.thinking_budgets.clone(),
        thinking_display: config.thinking_display.clone(),
        transport: config.transport,
        cache_retention: config.cache_retention,
        send_session_affinity_headers: config.send_session_affinity_headers,
        prompt_suffix: config.prompt_suffix.clone(),
        on_payload: config.on_payload.clone(),
        on_response: config.on_response.clone(),
        ..Default::default()
    };

    let stream_fn = config
        .stream_fn
        .as_ref()
        .ok_or("No stream function configured")?;
    let mut response = stream_fn(settings.model.clone(), llm_context, options)?;

    let mut added_partial = false;
    while let Some(event) = response.next().await {
        match event {
            AssistantMessageEvent::Start { partial } => {
                let message = AgentMessage::Assistant((*partial).clone());
                context.messages.push(message.clone());
                added_partial = true;
                emit(AgentEvent::MessageStart { message });
            }
            AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. } => {
                return Ok(finish_response(&response, context, added_partial, emit).await);
            }
            event => {
                if added_partial {
                    // One copy, shared by the listeners. The context is borrowed
                    // by this loop for the whole stream and `finish_response`
                    // puts the final message in its place, so it does not follow
                    // each delta. The listeners get the event without its partial:
                    // a listener that kept the provider's `Arc` would make the
                    // provider copy the whole message on its next write.
                    let message = Arc::new(AgentMessage::Assistant(partial_of(&event).clone()));
                    emit(AgentEvent::MessageUpdate {
                        assistant_message_event: Arc::new(event.without_partial()),
                        message,
                    });
                }
            }
        }
    }
    Ok(finish_response(&response, context, added_partial, emit).await)
}

fn partial_of(event: &AssistantMessageEvent) -> &AssistantMessage {
    match event {
        AssistantMessageEvent::Start { partial }
        | AssistantMessageEvent::TextStart { partial, .. }
        | AssistantMessageEvent::TextDelta { partial, .. }
        | AssistantMessageEvent::TextEnd { partial, .. }
        | AssistantMessageEvent::ThinkingStart { partial, .. }
        | AssistantMessageEvent::ThinkingDelta { partial, .. }
        | AssistantMessageEvent::ThinkingEnd { partial, .. }
        | AssistantMessageEvent::ToolCallStart { partial, .. }
        | AssistantMessageEvent::ToolCallDelta { partial, .. }
        | AssistantMessageEvent::ToolCallEnd { partial, .. } => partial,
        AssistantMessageEvent::Done { message } => message,
        AssistantMessageEvent::Error { error } => error,
    }
}

async fn finish_response(
    response: &hoocode_ai_stream::AssistantMessageEventStream,
    context: &mut AgentContext,
    added_partial: bool,
    emit: &mut AgentEventSink,
) -> AssistantMessage {
    let final_message = response.result().await;
    if added_partial {
        if let Some(last) = context.messages.last_mut() {
            *last = AgentMessage::Assistant(final_message.clone());
        }
    } else {
        context
            .messages
            .push(AgentMessage::Assistant(final_message.clone()));
        emit(AgentEvent::MessageStart {
            message: AgentMessage::Assistant(final_message.clone()),
        });
    }
    emit(AgentEvent::MessageEnd {
        message: AgentMessage::Assistant(final_message.clone()),
    });
    final_message
}

// ---------------------------------------------------------------------------
// Tool execution
// ---------------------------------------------------------------------------

struct ExecutedToolCallBatch {
    messages: Vec<ToolResultMessage>,
    terminate: bool,
}

/// A tool call ready to run, with its (possibly hook-rewritten) arguments.
struct PreparedToolCall {
    tool_call: AgentToolCall,
    tool: AgentTool,
    args: serde_json::Value,
}

enum Preparation {
    Prepared(Box<PreparedToolCall>),
    Immediate {
        result: AgentToolResult,
        is_error: bool,
    },
}

struct ExecutedOutcome {
    result: AgentToolResult,
    is_error: bool,
}

#[derive(Clone)]
struct FinalizedOutcome {
    tool_call: AgentToolCall,
    result: AgentToolResult,
    is_error: bool,
    /// Wall-clock time the call ran, from its start to its settlement. Stored
    /// on the result message as `durationMs`, so a rebuilt transcript shows it.
    duration: Option<Duration>,
}

fn tool_calls_of(tools: &AgentTools, message: &AssistantMessage) -> Vec<AgentToolCall> {
    message
        .content
        .iter()
        .filter_map(|c| match c {
            Content::ToolCall(tc) => Some(AgentToolCall {
                id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
                origin: tools
                    .find(&tc.name)
                    .map_or(ToolOrigin::BuiltIn, |t| t.origin.clone()),
            }),
            _ => None,
        })
        .collect()
}

/// `executeToolCalls`: background calls are dispatched first (placeholder
/// results), foreground calls run sequentially or in parallel, and the result
/// messages come back in the assistant's tool-call order.
async fn execute_tool_calls(
    context: &AgentContext,
    assistant_message: &AssistantMessage,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
    background: &BackgroundTaskManager,
) -> ExecutedToolCallBatch {
    let tool_calls = tool_calls_of(&context.tools, assistant_message);
    let (background_calls, foreground_calls): (Vec<_>, Vec<_>) =
        tool_calls.iter().cloned().partition(|tc| {
            context
                .tools
                .find(&tc.name)
                .is_some_and(|t| t.is_background(tc))
        });

    let background_messages = dispatch_background_tool_calls(
        context,
        assistant_message,
        background_calls,
        config,
        emit,
        background,
    );

    let mut foreground = ExecutedToolCallBatch {
        messages: Vec::new(),
        terminate: false,
    };
    if !foreground_calls.is_empty() {
        let has_sequential = foreground_calls.iter().any(|tc| {
            context
                .tools
                .find(&tc.name)
                .is_some_and(|t| t.execution_mode == Some(ToolExecutionMode::Sequential))
        });
        foreground = if config.tool_execution == ToolExecutionMode::Sequential || has_sequential {
            execute_tool_calls_sequential(
                context,
                assistant_message,
                foreground_calls,
                config,
                emit,
            )
            .await
        } else {
            execute_tool_calls_parallel(context, assistant_message, foreground_calls, config, emit)
                .await
        };
    }

    let mut by_id: HashMap<String, ToolResultMessage> = background_messages
        .into_iter()
        .chain(foreground.messages)
        .map(|m| (m.tool_call_id.clone(), m))
        .collect();
    ExecutedToolCallBatch {
        messages: tool_calls
            .iter()
            .filter_map(|tc| by_id.remove(&tc.id))
            .collect(),
        // Only foreground results can end the run early.
        terminate: foreground.terminate,
    }
}

fn emit_tool_execution_start(
    context: &AgentContext,
    tool_call: &AgentToolCall,
    emit: &mut AgentEventSink,
) {
    emit(AgentEvent::ToolExecutionStart {
        tool_call_id: tool_call.id.clone(),
        tool_name: tool_call.name.clone(),
        args: tool_call.arguments.clone(),
        origin: context
            .tools
            .find(&tool_call.name)
            .map(|t| t.origin.clone()),
        render: context
            .tools
            .find(&tool_call.name)
            .and_then(|t| t.render.clone()),
    });
}

fn emit_tool_execution_end(finalized: &FinalizedOutcome, emit: &mut AgentEventSink) {
    emit(AgentEvent::ToolExecutionEnd {
        tool_call_id: finalized.tool_call.id.clone(),
        tool_name: finalized.tool_call.name.clone(),
        result: finalized.result.clone(),
        is_error: finalized.is_error,
    });
}

/// `emitToolResultMessage`: announce a tool result as a message.
fn emit_tool_result_message(message: &ToolResultMessage, emit: &mut AgentEventSink) {
    emit(AgentEvent::MessageStart {
        message: AgentMessage::ToolResult(message.clone()),
    });
    emit(AgentEvent::MessageEnd {
        message: AgentMessage::ToolResult(message.clone()),
    });
}

fn create_tool_result_message(finalized: &FinalizedOutcome) -> ToolResultMessage {
    ToolResultMessage {
        duration_ms: finalized.duration.map(|d| d.as_millis() as u64),
        tool_call_id: finalized.tool_call.id.clone(),
        tool_name: finalized.tool_call.name.clone(),
        content: finalized.result.content.clone(),
        // `details` is omitted when the tool set none.
        details: (!finalized.result.details.is_null()).then(|| finalized.result.details.clone()),
        is_error: finalized.is_error,
        timestamp: ai_types::now_ms(),
    }
}

/// `createErrorToolResult`: the message as the only text, empty details.
fn create_error_tool_result(message: String) -> AgentToolResult {
    AgentToolResult {
        content: vec![Content::text(message)],
        details: serde_json::json!({}),
        terminate: false,
    }
}

/// How long a tool may take to return its own result once the run is aborted
/// (a killed `Shell` call reports its partial output), unless the tool sets
/// its own [`AgentTool::abort_grace`]. After that the loop writes the result
/// itself and stops waiting; the tool is left to finish on the blocking pool.
/// Well under the shutdown's abort deadline.
const ABORT_GRACE: Duration = Duration::from_millis(250);

fn abort_grace_of(tool: &AgentTool) -> Duration {
    tool.abort_grace.unwrap_or(ABORT_GRACE)
}

/// Why a call has no result of its own when the run is aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CutShort {
    /// It was running and did not settle within [`ABORT_GRACE`].
    Unfinished,
    /// The abort landed before it started.
    NotRun,
}

fn is_aborted(config: &AgentLoopConfig) -> bool {
    config.signal.as_ref().is_some_and(|s| s.aborted())
}

/// The error result for a call the abort cut short. Every tool call of a
/// persisted assistant message gets one, so a replay shows what happened.
fn aborted_outcome(
    tool_call: &AgentToolCall,
    config: &AgentLoopConfig,
    cut: CutShort,
) -> FinalizedOutcome {
    let session_ending = config
        .session_ending
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::SeqCst));
    let text = match (cut, session_ending) {
        (CutShort::Unfinished, false) => {
            "Aborted by the user before this call finished; it may still complete in the background"
        }
        (CutShort::Unfinished, true) => {
            "Session ended before this call finished; it may still complete in the background"
        }
        (CutShort::NotRun, false) => "Not run: the turn was aborted",
        (CutShort::NotRun, true) => "Not run: the session ended",
    };
    immediate_outcome(tool_call, create_error_tool_result(text.to_string()), true)
}

/// Resolves `grace` after `signal` aborts; never without a signal.
async fn abort_grace_elapsed(signal: Option<AbortSignal>, grace: Duration) {
    match signal {
        Some(signal) => {
            signal.cancelled().await;
            tokio::time::sleep(grace).await;
        }
        None => std::future::pending().await,
    }
}

fn should_terminate_tool_batch(finalized: &[FinalizedOutcome]) -> bool {
    !finalized.is_empty() && finalized.iter().all(|f| f.result.terminate)
}

fn immediate_outcome(
    tool_call: &AgentToolCall,
    result: AgentToolResult,
    is_error: bool,
) -> FinalizedOutcome {
    FinalizedOutcome {
        tool_call: tool_call.clone(),
        result,
        is_error,
        duration: None,
    }
}

async fn execute_tool_calls_sequential(
    context: &AgentContext,
    assistant_message: &AssistantMessage,
    tool_calls: Vec<AgentToolCall>,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
) -> ExecutedToolCallBatch {
    let mut finalized_calls = Vec::new();
    let mut messages = Vec::new();
    for tool_call in tool_calls {
        emit_tool_execution_start(context, &tool_call, emit);
        let started = Instant::now();
        // After an abort the rest of the batch is answered, not run.
        let preparation = if is_aborted(config) {
            None
        } else {
            Some(prepare_tool_call(
                context,
                assistant_message,
                &tool_call,
                config,
            ))
        };
        let mut finalized = match preparation {
            None => aborted_outcome(&tool_call, config, CutShort::NotRun),
            Some(Preparation::Immediate { result, is_error }) => {
                immediate_outcome(&tool_call, result, is_error)
            }
            Some(Preparation::Prepared(prepared)) => {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let run = execute_prepared_tool_call(&prepared, config.signal.clone(), Some(tx));
                tokio::pin!(run);
                let grace =
                    abort_grace_elapsed(config.signal.clone(), abort_grace_of(&prepared.tool));
                tokio::pin!(grace);
                let executed = loop {
                    tokio::select! {
                        biased;
                        Some(update) = rx.recv() => emit(update),
                        executed = &mut run => break Some(executed),
                        _ = &mut grace => break None,
                    }
                };
                while let Ok(update) = rx.try_recv() {
                    emit(update);
                }
                match executed {
                    Some(executed) => finalize_executed_tool_call(
                        context,
                        assistant_message,
                        &prepared,
                        executed,
                        config,
                    ),
                    None => aborted_outcome(&tool_call, config, CutShort::Unfinished),
                }
            }
        };
        finalized.duration = Some(started.elapsed());
        emit_tool_execution_end(&finalized, emit);
        let message = create_tool_result_message(&finalized);
        emit_tool_result_message(&message, emit);
        messages.push(message);
        finalized_calls.push(finalized);
    }
    ExecutedToolCallBatch {
        terminate: should_terminate_tool_batch(&finalized_calls),
        messages,
    }
}

/// A started call: its index in the batch and its outcome once it settles.
type RunningCall =
    std::pin::Pin<Box<dyn std::future::Future<Output = (usize, ExecutedOutcome, Duration)> + Send>>;

/// Starts a parallel batch's prepared calls in call order, one per free slot of
/// `limit` (`performance.maxParallelTools`). A call takes its slot here, before
/// it is spawned; only then does an `ordered_start` call take its turn on the
/// [`Turnstile`]. The slot is held by the call's future and freed when the call
/// settles. Slots always go to the earliest unfinished calls, so every
/// turn-holder's predecessors are already running and reach their dispatch
/// point. That rules out the deadlock where a call waits for a turn that no
/// running call can give.
struct SlotLauncher {
    limit: ParallelToolLimit,
    signal: Option<AbortSignal>,
    updates: UpdateSender,
    turnstile: Arc<Turnstile>,
    ordered_starts: usize,
}

impl SlotLauncher {
    /// Starts waiting calls, in call order, until no slot is free.
    fn fill(
        &mut self,
        waiting: &mut VecDeque<usize>,
        running: &mut FuturesUnordered<RunningCall>,
        prepared_calls: &[Option<Box<PreparedToolCall>>],
    ) {
        while let Some(&index) = waiting.front() {
            // Take the slot before the call exists as a task.
            let Some(slot) = self.limit.try_acquire() else {
                break;
            };
            waiting.pop_front();
            let prepared = prepared_calls[index]
                .as_ref()
                .expect("a waiting call was prepared");
            let order = prepared.tool.ordered_start.then(|| {
                self.ordered_starts += 1;
                (self.turnstile.clone(), self.ordered_starts - 1)
            });
            let tool = prepared.tool.clone();
            let tool_call = prepared.tool_call.clone();
            let args = prepared.args.clone();
            let signal = self.signal.clone();
            let updates = self.updates.clone();
            running.push(Box::pin(async move {
                // Released when this call settles, before the batch sees the result.
                let _slot = slot;
                let started = Instant::now();
                let executed = run_tool(tool, tool_call, args, signal, Some(updates), order).await;
                (index, executed, started.elapsed())
            }));
        }
    }
}

/// `executeToolCallsParallel`: prepared tools run concurrently, at most
/// `config.max_parallel_tools` at a time, started in call order.
/// `tool_execution_end` is emitted as each settles, result messages after the
/// whole batch in call order.
async fn execute_tool_calls_parallel(
    context: &AgentContext,
    assistant_message: &AssistantMessage,
    tool_calls: Vec<AgentToolCall>,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
) -> ExecutedToolCallBatch {
    let mut finalized: Vec<Option<FinalizedOutcome>> = vec![None; tool_calls.len()];
    let mut prepared_calls: Vec<Option<Box<PreparedToolCall>>> = Vec::new();
    let mut waiting: VecDeque<usize> = VecDeque::new();

    for (index, tool_call) in tool_calls.iter().enumerate() {
        emit_tool_execution_start(context, tool_call, emit);
        if is_aborted(config) {
            // Not prepared, so no permission prompt for a call that won't run.
            let outcome = aborted_outcome(tool_call, config, CutShort::NotRun);
            emit_tool_execution_end(&outcome, emit);
            finalized[index] = Some(outcome);
            prepared_calls.push(None);
            continue;
        }
        match prepare_tool_call(context, assistant_message, tool_call, config) {
            Preparation::Immediate { result, is_error } => {
                let outcome = immediate_outcome(tool_call, result, is_error);
                emit_tool_execution_end(&outcome, emit);
                finalized[index] = Some(outcome);
                prepared_calls.push(None);
            }
            Preparation::Prepared(prepared) => {
                prepared_calls.push(Some(prepared));
                waiting.push_back(index);
            }
        }
    }

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut launcher = SlotLauncher {
        limit: ParallelToolLimit::new(config.max_parallel_tools),
        signal: config.signal.clone(),
        updates: tx,
        turnstile: Arc::new(Turnstile::default()),
        ordered_starts: 0,
    };
    let mut running: FuturesUnordered<RunningCall> = FuturesUnordered::new();
    if !is_aborted(config) {
        launcher.fill(&mut waiting, &mut running, &prepared_calls);
    }
    // The batch waits as long as its most patient call.
    let batch_grace = prepared_calls
        .iter()
        .flatten()
        .map(|p| abort_grace_of(&p.tool))
        .max()
        .unwrap_or(ABORT_GRACE);
    let grace = abort_grace_elapsed(config.signal.clone(), batch_grace);
    tokio::pin!(grace);

    while !running.is_empty() {
        let mut settled = None;
        let mut grace_over = false;
        tokio::select! {
            biased;
            Some(update) = rx.recv() => emit(update),
            Some(done) = running.next() => settled = Some(done),
            _ = &mut grace => grace_over = true,
        }
        if grace_over {
            // Stop waiting: the calls still running are answered below and
            // left to finish on the blocking pool.
            break;
        }
        if let Some((index, executed, elapsed)) = settled {
            let prepared = prepared_calls[index]
                .as_ref()
                .expect("a running call was prepared");
            let mut outcome =
                finalize_executed_tool_call(context, assistant_message, prepared, executed, config);
            outcome.duration = Some(elapsed);
            emit_tool_execution_end(&outcome, emit);
            finalized[index] = Some(outcome);
            // The freed slot goes to the next call in order; none after an abort.
            if !is_aborted(config) {
                launcher.fill(&mut waiting, &mut running, &prepared_calls);
            }
        }
    }
    drop(running);
    while let Ok(update) = rx.try_recv() {
        emit(update);
    }
    // Calls the abort cut short: still running when the grace ran out, or
    // never started.
    for (index, tool_call) in tool_calls.iter().enumerate() {
        if finalized[index].is_none() {
            let cut = if waiting.contains(&index) {
                CutShort::NotRun
            } else {
                CutShort::Unfinished
            };
            let outcome = aborted_outcome(tool_call, config, cut);
            emit_tool_execution_end(&outcome, emit);
            finalized[index] = Some(outcome);
        }
    }

    let finalized: Vec<FinalizedOutcome> = finalized.into_iter().flatten().collect();
    let mut messages = Vec::new();
    for outcome in &finalized {
        let message = create_tool_result_message(outcome);
        emit_tool_result_message(&message, emit);
        messages.push(message);
    }
    ExecutedToolCallBatch {
        terminate: should_terminate_tool_batch(&finalized),
        messages,
    }
}

/// `prepareToolCall`: find the tool, apply `prepareArguments`, validate, then
/// the permission gate and `beforeToolCall`. Failures become error results.
fn prepare_tool_call(
    context: &AgentContext,
    assistant_message: &AssistantMessage,
    tool_call: &AgentToolCall,
    config: &AgentLoopConfig,
) -> Preparation {
    let Some(tool) = context.tools.find(&tool_call.name) else {
        return Preparation::Immediate {
            result: create_error_tool_result(format!("Tool {} not found", tool_call.name)),
            is_error: true,
        };
    };
    let immediate_error = |message: String| Preparation::Immediate {
        result: create_error_tool_result(message),
        is_error: true,
    };

    let prepared_args = match &tool.prepare_arguments {
        Some(prepare) => prepare(tool_call.arguments.clone()),
        None => tool_call.arguments.clone(),
    };
    let validated_args = match validate_tool_arguments(tool, prepared_args) {
        Ok(args) => args,
        Err(message) => return immediate_error(message),
    };
    // A preflight refusal asks nobody; its arguments are what the gate shows and what runs.
    let checked_call;
    let (validated_args, gate_call) = match &tool.preflight {
        None => (validated_args, tool_call),
        Some(preflight) => match preflight(validated_args) {
            Err(message) => return immediate_error(message),
            Ok(args) => {
                checked_call = AgentToolCall {
                    arguments: args.clone(),
                    ..tool_call.clone()
                };
                (args, &checked_call)
            }
        },
    };

    // A preflight can take a while: a run stopped meanwhile never asks the user.
    if tool.preflight.is_some() && is_aborted(config) {
        return immediate_error("Not run: the turn was aborted".into());
    }

    // hoocode permission gate (not in hoocode's loop; its extensions block via hooks).
    if let Some(gate) = &config.permission_gate {
        if let PermissionDecision::Deny { reason } = gate.request(gate_call) {
            return immediate_error(reason);
        }
    }

    let mut args = validated_args;
    if let Some(before) = &config.before_tool_call {
        let mut before_context = BeforeToolCallContext {
            assistant_message: assistant_message.clone(),
            tool_call: tool_call.clone(),
            args,
            context: context.clone(),
        };
        match before(&mut before_context, config.signal.clone()) {
            Ok(Some(result)) if result.block => {
                return immediate_error(
                    result
                        .reason
                        .filter(|r| !r.is_empty())
                        .unwrap_or_else(|| "Tool execution was blocked".to_string()),
                );
            }
            Ok(_) => {}
            Err(e) => return immediate_error(e.to_string()),
        }
        args = before_context.args;
    }

    Preparation::Prepared(Box::new(PreparedToolCall {
        tool_call: tool_call.clone(),
        tool: tool.clone(),
        args,
    }))
}

/// `validateToolArguments`: TypeBox `Value.Convert` (or JSON-schema coercion
/// for plain-schema tools), then validation with TypeBox's error text.
fn validate_tool_arguments(
    tool: &AgentTool,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let origin = if tool.plain_json_schema {
        hoocode_ai_util::SchemaOrigin::PlainJson
    } else {
        hoocode_ai_util::SchemaOrigin::TypeBox
    };
    hoocode_ai_util::validate_tool_arguments(&tool.name, &tool.parameters, &args, origin)
}

type UpdateSender = tokio::sync::mpsc::UnboundedSender<AgentEvent>;

async fn execute_prepared_tool_call(
    prepared: &PreparedToolCall,
    signal: Option<AbortSignal>,
    updates: Option<UpdateSender>,
) -> ExecutedOutcome {
    run_tool(
        prepared.tool.clone(),
        prepared.tool_call.clone(),
        prepared.args.clone(),
        signal,
        updates,
        None,
    )
    .await
}

/// Start order of a parallel batch's `ordered_start` calls: call `n` begins
/// once `next == n`, and moves `next` on at its dispatch point.
#[derive(Default)]
struct Turnstile {
    next: std::sync::Mutex<usize>,
    turn: std::sync::Condvar,
}

impl Turnstile {
    fn wait_for(&self, seq: usize) {
        let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
        while *next != seq {
            next = self.turn.wait(next).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release(&self, seq: usize) {
        *self.next.lock().unwrap_or_else(|e| e.into_inner()) = seq + 1;
        self.turn.notify_all();
    }
}

/// Run a tool's synchronous `execute` on the blocking pool. Its `onUpdate`
/// partial results go to `updates` as `tool_execution_update` events.
/// `order` (an `ordered_start` call in a parallel batch) holds the start until
/// the earlier ordered calls reached their dispatch point.
async fn run_tool(
    tool: AgentTool,
    tool_call: AgentToolCall,
    args: serde_json::Value,
    signal: Option<AbortSignal>,
    updates: Option<UpdateSender>,
    order: Option<(Arc<Turnstile>, usize)>,
) -> ExecutedOutcome {
    let on_update: AgentToolUpdateCallback = {
        let tool_call = tool_call.clone();
        Box::new(move |partial_result| {
            if let Some(tx) = &updates {
                let _ = tx.send(AgentEvent::ToolExecutionUpdate {
                    tool_call_id: tool_call.id.clone(),
                    tool_name: tool_call.name.clone(),
                    args: tool_call.arguments.clone(),
                    partial_result,
                });
            }
        })
    };
    let execute = tool.execute.clone();
    let id = tool_call.id.clone();
    let outcome = tokio::task::spawn_blocking(move || match order {
        Some((turnstile, seq)) => {
            turnstile.wait_for(seq);
            let release = Box::new(move || turnstile.release(seq));
            hoocode_agent_types::dispatch::with_dispatch_hook(release, || {
                execute(id, args, signal, Some(on_update))
            })
        }
        None => execute(id, args, signal, Some(on_update)),
    })
    .await
    .unwrap_or_else(|e| Err(format!("tool task failed: {e}").into()));
    match outcome {
        Ok(result) => ExecutedOutcome {
            result,
            is_error: false,
        },
        Err(e) => ExecutedOutcome {
            result: create_error_tool_result(e.to_string()),
            is_error: true,
        },
    }
}

/// `finalizeExecutedToolCall`: apply `afterToolCall` overrides; a failing
/// hook turns the result into an error.
fn finalize_executed_tool_call(
    context: &AgentContext,
    assistant_message: &AssistantMessage,
    prepared: &PreparedToolCall,
    executed: ExecutedOutcome,
    config: &AgentLoopConfig,
) -> FinalizedOutcome {
    let mut result = executed.result;
    let mut is_error = executed.is_error;
    if let Some(after) = &config.after_tool_call {
        let after_context = AfterToolCallContext {
            assistant_message: assistant_message.clone(),
            tool_call: prepared.tool_call.clone(),
            args: prepared.args.clone(),
            result: result.clone(),
            is_error,
            context: context.clone(),
        };
        match after(after_context, config.signal.clone()) {
            Ok(Some(overrides)) => {
                result = AgentToolResult {
                    content: overrides.content.unwrap_or(result.content),
                    details: overrides.details.unwrap_or(result.details),
                    terminate: overrides.terminate.unwrap_or(result.terminate),
                };
                is_error = overrides.is_error.unwrap_or(is_error);
            }
            Ok(None) => {}
            Err(e) => {
                result = create_error_tool_result(e.to_string());
                is_error = true;
            }
        }
    }
    FinalizedOutcome {
        tool_call: prepared.tool_call.clone(),
        result,
        is_error,
        duration: None,
    }
}

// ---------------------------------------------------------------------------
// Background tools
// ---------------------------------------------------------------------------

/// `dispatchBackgroundToolCalls`: answer each call with a placeholder now and
/// run the tool detached; its result arrives as a later message.
fn dispatch_background_tool_calls(
    context: &AgentContext,
    assistant_message: &AssistantMessage,
    tool_calls: Vec<AgentToolCall>,
    config: &AgentLoopConfig,
    emit: &mut AgentEventSink,
    background: &BackgroundTaskManager,
) -> Vec<ToolResultMessage> {
    let mut messages = Vec::new();
    let batch = background.next_batch();
    for tool_call in tool_calls {
        emit_tool_execution_start(context, &tool_call, emit);
        if is_aborted(config) {
            // Not prepared, so no permission prompt for a call that won't run.
            let finalized = aborted_outcome(&tool_call, config, CutShort::NotRun);
            emit_tool_execution_end(&finalized, emit);
            let message = create_tool_result_message(&finalized);
            emit_tool_result_message(&message, emit);
            messages.push(message);
            continue;
        }
        let prepared = match prepare_tool_call(context, assistant_message, &tool_call, config) {
            Preparation::Immediate { result, is_error } => {
                let finalized = immediate_outcome(&tool_call, result, is_error);
                emit_tool_execution_end(&finalized, emit);
                let message = create_tool_result_message(&finalized);
                emit_tool_result_message(&message, emit);
                messages.push(message);
                continue;
            }
            Preparation::Prepared(prepared) => prepared,
        };

        // A tool with a preflight describes the call it will run, not the call as written.
        let described = match prepared.tool.preflight {
            Some(_) => AgentToolCall {
                arguments: prepared.args.clone(),
                ..tool_call.clone()
            },
            None => tool_call.clone(),
        };
        let mut placeholder =
            create_background_placeholder_outcome(&described, &prepared.tool, config);
        placeholder.tool_call = tool_call.clone();
        emit_tool_execution_end(&placeholder, emit);
        let message = create_tool_result_message(&placeholder);
        emit_tool_result_message(&message, emit);
        messages.push(message);

        let signal = config.background_signal.clone().or(config.signal.clone());
        background.spawn(prepared, signal, assistant_message.clone(), batch);
    }
    messages
}

/// `createBackgroundPlaceholderOutcome`. The tool's own placeholder wins: only
/// the tool knows the handle it will give the run (an Agent call's
/// `explore#2`), and a model told only "Started \"Agent\"" for each of several
/// calls cannot tell its runs apart.
fn create_background_placeholder_outcome(
    tool_call: &AgentToolCall,
    tool: &AgentTool,
    config: &AgentLoopConfig,
) -> FinalizedOutcome {
    let text = tool
        .background_placeholder
        .as_ref()
        .and_then(|make| make(tool_call))
        .or_else(|| {
            config
                .create_background_placeholder
                .as_ref()
                .and_then(|make| make(tool_call.clone()))
        })
        .unwrap_or_else(|| {
            format!(
                "Started \"{}\" in the background. Its result will arrive as a follow-up message once it finishes — keep working in the meantime.",
                tool_call.name
            )
        });
    FinalizedOutcome {
        tool_call: tool_call.clone(),
        result: AgentToolResult {
            content: vec![Content::text(text)],
            details: serde_json::json!({"background": true, "status": "running"}),
            terminate: false,
        },
        is_error: false,
        duration: None,
    }
}

/// A background Agent result opens its body with the run's handle:
/// `explore#4 ("what it was for") finished ● — …`. The handle's resume
/// label, the description travelling with it, and the body's own verdict
/// (its mark and its `done`/`failed`/`cancelled` word) for the result
/// header; `None` when the body carries no handle — another background
/// tool, or a shape this loop did not write — where the header keeps its
/// current tool-and-call-id form. The call id is never altered: the
/// transcript looks runs up by it.
fn background_agent_handle(
    result: &AgentToolResult,
) -> Option<(String, String, &'static str, &'static str)> {
    let first = result.content.iter().find_map(|block| match block {
        Content::Text(text) => {
            let line = text.text.lines().next()?.trim();
            (!line.is_empty()).then(|| line.to_string())
        }
        _ => None,
    })?;
    let (label, rest) = first.split_once(' ')?;
    if !label.contains('#') || label.contains(['"', '(', ')']) {
        return None;
    }
    let (description, rest) = match rest.strip_prefix("(\"") {
        Some(after) => {
            let (description, after) = after.split_once("\")")?;
            (description.to_string(), after.trim_start().to_string())
        }
        None => (String::new(), rest.to_string()),
    };
    // The marks are the shared glyph set's (`●` `⊗`); sessions saved before
    // 2026-12-13 carry `✓` `✗` `⊘`, which still parse.
    let (mark, word) = [
        ("finished ●", ("●", "done")),
        ("failed ⊗", ("⊗", "failed")),
        ("cancelled ⊗", ("⊗", "cancelled")),
        ("finished ✓", ("●", "done")),
        ("failed ✗", ("⊗", "failed")),
        ("cancelled ⊘", ("⊗", "cancelled")),
    ]
    .iter()
    .find_map(|(verdict, mark_word)| rest.starts_with(verdict).then_some(*mark_word))?;
    Some((label.to_string(), description, mark, word))
}

/// A description as a target: surrounding quotes go, the words stay.
fn strip_surrounding_quotes(description: &str) -> String {
    let trimmed = description.trim();
    for quote in ['"', '\''] {
        if trimmed.len() >= 2 && trimmed.starts_with(quote) && trimmed.ends_with(quote) {
            let inner = &trimmed[quote.len_utf8()..trimmed.len() - quote.len_utf8()];
            return inner.to_string();
        }
    }
    trimmed.to_string()
}

/// The model's short name: no provider, no `claude-` prefix. Mirrors the
/// transcript widget's `short_model`.
fn short_model(id: &str) -> String {
    let name = id.trim().rsplit('/').next().unwrap_or(id.trim());
    name.strip_prefix("claude-").unwrap_or(name).to_string()
}

/// The short model name from the body's `[model: …]` marker; `None` when
/// the body carries no marker. String ops only: no new deps for one marker.
fn background_model(result: &AgentToolResult) -> Option<String> {
    result.content.iter().find_map(|block| match block {
        Content::Text(text) => {
            let (_, after) = text.text.split_once("[model:")?;
            let marker = after.split([',', ']']).next()?.trim();
            (!marker.is_empty()).then(|| short_model(marker))
        }
        _ => None,
    })
}

/// `createDefaultBackgroundResultMessage`: a two-line glance header, then
/// the body unchanged. Line 1 is the run
/// (`› ● explore#4  audit the db layer · done · haiku-5-5`); line 2 is the
/// machine line: the raw call id verbatim — the transcript looks the run's
/// elapsed time up by that exact string — the resume label, and where the
/// full result sits. A result whose body carries no run handle keeps the
/// tool-and-call-id line: another background tool, or a shape this loop did
/// not write.
fn create_default_background_result_message(finalized: &FinalizedOutcome) -> AgentMessage {
    let header = match background_agent_handle(&finalized.result) {
        Some((label, description, mark, word)) => {
            let description = strip_surrounding_quotes(&description);
            let target = if description.is_empty() {
                String::new()
            } else {
                format!("  {description}")
            };
            let model = background_model(&finalized.result)
                .map(|model| format!(" · {model}"))
                .unwrap_or_default();
            let id = &finalized.tool_call.id;
            format!(
                "› {mark} {label}{target} · {word}{model}\n  {id} · resume_task_id: {label} · full result below\n"
            )
        }
        None => {
            let verb = if finalized.is_error {
                "failed"
            } else {
                "finished"
            };
            format!(
                "Background tool \"{}\" (id {}) {verb}:",
                finalized.tool_call.name, finalized.tool_call.id
            )
        }
    };
    let mut content = vec![Content::text(header)];
    content.extend(finalized.result.content.iter().cloned());
    AgentMessage::User(UserMessage {
        content: content.into(),
        timestamp: ai_types::now_ms(),
    })
}

/// A settled background task, finalized when the loop collects it.
enum SettledBackgroundTask {
    Executed {
        prepared: Box<PreparedToolCall>,
        assistant_message: Box<AssistantMessage>,
        executed: ExecutedOutcome,
    },
    /// The task itself failed (a panic in the tool).
    Failed(String),
}

impl SettledBackgroundTask {
    fn is_error(&self) -> bool {
        match self {
            Self::Executed { executed, .. } => executed.is_error,
            Self::Failed(_) => true,
        }
    }

    /// The model collected this result with another call before it arrived.
    fn is_already_read(&self) -> bool {
        match self {
            Self::Executed { executed, .. } => {
                let details = &executed.result.details;
                details.get(ALREADY_READ).and_then(|read| read.as_bool()) == Some(true)
            }
            Self::Failed(_) => false,
        }
    }
}

fn background_result_message(
    context: &AgentContext,
    config: &AgentLoopConfig,
    settled: SettledBackgroundTask,
) -> AgentMessage {
    match settled {
        SettledBackgroundTask::Executed {
            prepared,
            assistant_message,
            executed,
        } => {
            let finalized = finalize_executed_tool_call(
                context,
                &assistant_message,
                &prepared,
                executed,
                config,
            );
            match &config.create_background_result_message {
                Some(make) => make(BackgroundToolResult {
                    tool_call: finalized.tool_call.clone(),
                    result: finalized.result.clone(),
                    is_error: finalized.is_error,
                }),
                None => create_default_background_result_message(&finalized),
            }
        }
        SettledBackgroundTask::Failed(message) => AgentMessage::User(UserMessage {
            content: vec![Content::text(format!(
                "A background tool failed unexpectedly: {message}"
            ))]
            .into(),
            timestamp: ai_types::now_ms(),
        }),
    }
}

type CountChangeFn = Arc<dyn Fn(usize) + Send + Sync>;

/// Most session managers kept at once. Past this, idle ones are evicted.
const MAX_SESSION_BACKGROUND_MANAGERS: usize = 64;

/// Background managers by session id. They outlive a single run, so a task
/// that settles after its run ended (error, abort, or a stop between runs) is
/// delivered by the next run of the same session instead of being dropped.
/// An entry is dropped when its run ends with no work left, and the map is capped.
static SESSION_BACKGROUND_TASKS: LazyLock<SessionRegistry> =
    LazyLock::new(SessionRegistry::default);

#[derive(Default)]
struct SessionRegistry {
    entries: Mutex<RegistryEntries>,
}

#[derive(Default)]
struct RegistryEntries {
    map: HashMap<String, RegistryEntry>,
    /// Bumped on every lookup; orders eviction (least recently used first).
    clock: u64,
}

struct RegistryEntry {
    manager: Arc<BackgroundTaskManager>,
    last_used: u64,
}

impl RegistryEntries {
    /// Evicts the least recently used entry that no live run holds. With
    /// `idle_only`, entries that still have work (in-flight tasks or undelivered
    /// results) are kept. Returns whether an entry was removed.
    fn evict_one(&mut self, idle_only: bool) -> bool {
        let victim = self
            .map
            .iter()
            .filter(|(_, e)| Arc::strong_count(&e.manager) == 1)
            .filter(|(_, e)| !idle_only || !e.manager.has_work())
            .min_by_key(|(_, e)| e.last_used)
            .map(|(id, _)| id.clone());
        match victim {
            Some(id) => self.map.remove(&id).is_some(),
            None => false,
        }
    }
}

/// How many background results of a session wait for its next run.
pub fn undelivered_results(session_id: &str) -> usize {
    let entries = SESSION_BACKGROUND_TASKS.entries.lock().unwrap();
    entries
        .map
        .get(session_id)
        .map_or(0, |entry| entry.manager.work.lock().unwrap().results.len())
}

impl SessionRegistry {
    /// The manager of `session_id`, created when missing. At `cap` entries an
    /// idle entry is evicted first, then one with undelivered work. Entries a
    /// live run holds are never evicted, so the map only exceeds `cap` while
    /// that many runs are live at once.
    fn manager_for(&self, session_id: &str, cap: usize) -> Arc<BackgroundTaskManager> {
        let mut entries = self.entries.lock().unwrap();
        entries.clock += 1;
        let now = entries.clock;
        if let Some(entry) = entries.map.get_mut(session_id) {
            entry.last_used = now;
            return entry.manager.clone();
        }
        while entries.map.len() >= cap {
            if !entries.evict_one(true) && !entries.evict_one(false) {
                break;
            }
        }
        let manager = Arc::new(BackgroundTaskManager::new(None));
        entries.map.insert(
            session_id.to_string(),
            RegistryEntry {
                manager: manager.clone(),
                last_used: now,
            },
        );
        manager
    }

    /// Drops `session_id`'s entry once its run has ended, when `manager` has no
    /// work left and no other run holds it (the map and the ending run: two).
    fn release(&self, session_id: &str, manager: &Arc<BackgroundTaskManager>) {
        let mut entries = self.entries.lock().unwrap();
        let ours = entries
            .map
            .get(session_id)
            .is_some_and(|e| Arc::ptr_eq(&e.manager, manager));
        if ours && !manager.has_work() && Arc::strong_count(manager) == 2 {
            entries.map.remove(session_id);
        }
    }
}

/// The background calls of one assistant message to one tool. Their results are
/// reported together.
type BatchKey = (u64, String);

/// What is in flight and what has settled but was not collected yet.
#[derive(Default)]
struct BackgroundWork {
    batches: u64,
    inflight: HashMap<BatchKey, usize>,
    results: Vec<(BatchKey, SettledBackgroundTask)>,
}

impl BackgroundWork {
    fn inflight_count(&self) -> usize {
        self.inflight.values().sum()
    }

    /// Whether a settled result may be reported now: its batch has ended. A call
    /// that failed is reported at once, and takes every settled one with it.
    fn is_ready(&self, key: &BatchKey) -> bool {
        !self.inflight.contains_key(key)
    }

    fn any_failed(&self) -> bool {
        self.results.iter().any(|(_, settled)| settled.is_error())
    }

    fn has_ready(&self) -> bool {
        self.any_failed() || self.results.iter().any(|(key, _)| self.is_ready(key))
    }
}

/// `createBackgroundTaskManager`: detached background tool runs.
struct BackgroundTaskManager {
    work: Arc<Mutex<BackgroundWork>>,
    settled: Arc<tokio::sync::Notify>,
    /// Set by each run that uses this manager.
    on_count_change: Mutex<Option<CountChangeFn>>,
}

impl BackgroundTaskManager {
    fn new(on_count_change: Option<CountChangeFn>) -> Self {
        Self {
            work: Arc::default(),
            settled: Arc::new(tokio::sync::Notify::new()),
            on_count_change: Mutex::new(on_count_change),
        }
    }

    /// The manager of `session_id`, shared by all of its runs. Without a
    /// session id the manager lasts for one run only.
    fn for_session(session_id: Option<&str>, on_count_change: Option<CountChangeFn>) -> Arc<Self> {
        let Some(session_id) = session_id else {
            return Arc::new(Self::new(on_count_change));
        };
        let manager =
            SESSION_BACKGROUND_TASKS.manager_for(session_id, MAX_SESSION_BACKGROUND_MANAGERS);
        *manager.on_count_change.lock().unwrap() = on_count_change;
        manager
    }

    /// Work is in flight, or a settled result waits to be collected.
    fn has_work(&self) -> bool {
        let work = self.work.lock().unwrap();
        !work.inflight.is_empty() || !work.results.is_empty()
    }

    /// The id for the background calls of one assistant message.
    fn next_batch(&self) -> u64 {
        let mut work = self.work.lock().unwrap();
        work.batches += 1;
        work.batches
    }

    fn drain_results(&self, collect: Collect) -> Vec<SettledBackgroundTask> {
        let mut work = self.work.lock().unwrap();
        let all = collect == Collect::All || work.any_failed();
        let settled = std::mem::take(&mut work.results);
        let (taken, held): (Vec<_>, Vec<_>) = settled
            .into_iter()
            .partition(|(key, _)| all || work.is_ready(key));
        work.results = held;
        taken.into_iter().map(|(_, settled)| settled).collect()
    }

    /// Resolves once a settled result may be reported: its batch has ended, or a
    /// call failed. At once when one waits already or nothing is in flight.
    async fn wait_for_ready(&self) {
        loop {
            let notified = self.settled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let work = self.work.lock().unwrap();
                if work.has_ready() || work.inflight.is_empty() {
                    return;
                }
            }
            notified.await;
        }
    }

    fn spawn(
        &self,
        prepared: Box<PreparedToolCall>,
        signal: Option<AbortSignal>,
        assistant_message: AssistantMessage,
        batch: u64,
    ) {
        let on_count_change = self.on_count_change.lock().unwrap().clone();
        let key: BatchKey = (batch, prepared.tool_call.name.clone());
        let count = {
            let mut work = self.work.lock().unwrap();
            *work.inflight.entry(key.clone()).or_default() += 1;
            work.inflight_count()
        };
        report_count(&on_count_change, count);

        let work = self.work.clone();
        let settled = self.settled.clone();
        let tool = prepared.tool.clone();
        let tool_call = prepared.tool_call.clone();
        let args = prepared.args.clone();
        tokio::spawn(async move {
            // Background tools own their lifecycle: no update events.
            let task = tokio::spawn(run_tool(tool, tool_call, args, signal, None, None));
            let outcome = match task.await {
                Ok(executed) => SettledBackgroundTask::Executed {
                    prepared,
                    assistant_message: Box::new(assistant_message),
                    executed,
                },
                Err(e) => SettledBackgroundTask::Failed(e.to_string()),
            };
            let count = {
                let mut work = work.lock().unwrap();
                if let Some(left) = work.inflight.get_mut(&key) {
                    *left -= 1;
                    if *left == 0 {
                        work.inflight.remove(&key);
                    }
                }
                work.results.push((key, outcome));
                work.inflight_count()
            };
            report_count(&on_count_change, count);
            settled.notify_waiters();
        });
    }
}

/// A throwing count callback must not break background dispatch.
fn report_count(callback: &Option<CountChangeFn>, count: usize) {
    if let Some(callback) = callback {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(count)));
    }
}

#[cfg(test)]
mod tests;
