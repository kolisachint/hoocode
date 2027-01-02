//! `core/tools/subagent.ts`: the `Task` tool (delegate a focused task to a
//! specialized subagent) and the `AgentOutput` tool (check on and collect
//! background subagents).
//!
//! The parent agent decides when to delegate and picks the agent with
//! `subagent_type`; the chosen agent runs as a separate child process with its own context (the
//! cold pool, or a warm RPC worker when enabled) and only its final answer
//! comes back. Background dispatches leave their body in the inbox and return
//! a compact notification; `AgentOutput` pulls it. Interactive rendering
//! (`renderCall`/`renderResult`) arrives with the TUI (phase 11).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hoocode_agent_types::{AgentToolCall, AgentToolResult, AgentToolUpdateCallback};
use hoocode_ai_types::{AbortSignal, Content, Model};
use hoocode_code_agent_session::provider_health::get_provider_exhaustion;
use hoocode_code_resources::{
    load_agent_registry, LoadAgentRegistryOptions, TASK_OUTPUT_TOOL_NAME, TASK_TOOL_NAME,
};
use hoocode_code_session::SessionManager;
use hoocode_code_task_store::{
    task_store, AgentStats, CreateTaskOptions, TaskAgentKind, TaskAgentPatch, TaskAgentState,
    TaskPatch, TaskSource, TaskStatus, TaskUsage,
};
use hoocode_code_tool_api::{ToolContext, ToolDefinition, ToolError};
use serde_json::{json, Map, Value};

use crate::agent_log::agent_log;
use crate::depth::{delegate_allow_list, is_delegate_allowed, ProcessEnv};
use crate::inbox::{named, subagent_inbox, CancelAsk, InboxRecord, TaskLifecycle};
use crate::instance::get_subagent_pool;
use crate::limits::DEFAULT_WAIT_TIMEOUT_MS;
use crate::model_categories::{ModelRequest, ModelSelection};
use crate::pool::TaskStatus as PoolTaskStatus;
use crate::pool::{
    run_transcript, DispatchOptions, PoolError, ResultStatus, SubagentPool, SubagentResult,
    TaskResult,
};
use crate::warm::{
    get_warm_subagent_pool, warm_subagents_enabled, WarmDispatchOptions, WarmProgressCallback,
    WarmRunResult,
};

pub use hoocode_code_resources::summarize_agent_description;

const TASK_MAIN_PROMPT: &str = include_str!("../templates/prompts/task-main.md");

/// Slack added to the pool's longest run budget (its resolved deadline plus the
/// load headroom, `SubagentPool::max_run_budget_ms`) before `AgentOutput` stops
/// believing a `running` record that the pool says nothing about.
const RECONCILE_SLACK_MS: u64 = 60 * 1000;

fn now_ms() -> u64 {
    hoocode_code_task_store::now_ms()
}

fn text_result(text: impl Into<String>, details: Value) -> AgentToolResult {
    AgentToolResult {
        content: vec![Content::text(text)],
        details,
        terminate: false,
    }
}

/// Names of agents whose definition opts out of the background default
/// (`background: false`). Every other agent runs in the background (card 9, D1).
fn collect_foreground_agent_names(cwd: &Path) -> HashSet<String> {
    load_agent_registry(&LoadAgentRegistryOptions::new(cwd.to_string_lossy()))
        .list()
        .iter()
        .filter(|a| a.background == Some(false))
        .map(|a| a.name.clone())
        .collect()
}

/// Whether a dispatch runs in the background. The call's `background` wins;
/// else background, unless the agent's definition says `background: false`.
fn runs_in_background(params: &Value, subagent_type: &str, foreground: &HashSet<String>) -> bool {
    lenient_bool(params.get("background")).unwrap_or_else(|| !foreground.contains(subagent_type))
}

/// `buildTaskMainPrompt`: the main-session delegation instructions appended
/// to the system prompt. One template for every project: every agent runs in
/// the background unless its definition or the call says otherwise.
pub fn build_task_main_prompt() -> String {
    TASK_MAIN_PROMPT.trim().to_string()
}

/// JS `.length` (UTF-16 units) and `slice(0, n)`.
fn js_truncate(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > max {
        format!("{}\u{2026}", String::from_utf16_lossy(&units[..max - 1]))
    } else {
        text.to_string()
    }
}

/// A glanceable task name: the first line, at most 8 words and 60 chars.
fn summarize(task: &str) -> String {
    let first = task.trim().split('\n').next().unwrap_or("").trim();
    if first.is_empty() {
        return "(task)".into();
    }
    let words: Vec<&str> = first.split_whitespace().collect();
    let name = if words.len() > 8 {
        format!("{}\u{2026}", words[..8].join(" "))
    } else {
        first.to_string()
    };
    js_truncate(&name, 60)
}

/// What a call is for: the first line of its `description` (at most 60
/// characters), else a summary of its prompt. Shown in the task panel and next
/// to the run's label wherever the model sees it, inside double quotes, so a
/// `"` in it becomes `'`.
fn call_summary(params: &Value) -> String {
    let description = str_param(params, "description")
        .map(|d| d.trim().lines().next().unwrap_or("").trim())
        .unwrap_or("");
    let summary = if description.is_empty() {
        summarize(str_param(params, "prompt").unwrap_or(""))
    } else {
        js_truncate(description, 60)
    };
    summary.replace('"', "'")
}

/// The session a call belongs to: the dispatching session's file. Runs,
/// labels and listings are per session (see [`crate::inbox`]).
fn session_key(ctx: Option<&ToolContext>) -> Option<String> {
    ctx.and_then(|c| c.session_file.as_ref())
        .map(|f| f.to_string_lossy().into_owned())
}

/// The placeholder result of a background Agent call: the label its run will
/// carry and what it is for. The label is reserved here (the loop makes
/// placeholders one by one in call order) and taken back by the call's
/// execute, so the handle the model is told is the handle the run gets.
///
/// Without it every background call was answered with the same
/// `Started "Agent" in the background` line: a model that dispatched two runs
/// of one agent type could not tell which `explore#N` was which, took one for
/// a duplicate, cancelled the wrong one and dispatched it again.
///
/// The run is listed (`starting`) from this moment, so a roster, status or
/// cancel in the model's next turn finds it even if its execute has not
/// started yet. `None` (the loop's generic line) when the call id is already
/// reserved in this message.
fn background_placeholder_text(call: &AgentToolCall, ctx: Option<&ToolContext>) -> Option<String> {
    let subagent_type = str_param(&call.arguments, "subagent_type")?;
    if subagent_type.trim().is_empty() {
        return None;
    }
    let session = session_key(ctx);
    let label = subagent_inbox().reserve_label(
        &call.id,
        subagent_type,
        &call_summary(&call.arguments),
        session.as_deref(),
    )?;
    let resumes = str_param(&call.arguments, "resume_task_id")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|id| format!(", continuing {id}"))
        .unwrap_or_default();
    Some(format!(
        "{} started in the background{resumes}. Its handle is {label}: AgentOutput(\"{label}\") shows its status, AgentOutput(\"{label}\", cancel: true) stops it. Its result arrives as a follow-up message; keep working.",
        named(&label, Some(&call_summary(&call.arguments)))
    ))
}

/// `formatDurationSecs` (hoocode `core/format-duration.ts`).
pub use hoocode_code_agent_session::format::format_duration_secs;

/// A pool task id for a dispatch (the pool's own format).
fn new_dispatch_task_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let suffix: String = (0..6)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            DIGITS[(seed % 36) as usize] as char
        })
        .collect();
    format!("dispatch-{}-{suffix}", now_ms())
}

/// The single in_progress main-agent TodoWrite item, when unambiguous.
fn linked_todo_id() -> Option<u64> {
    let in_progress: Vec<u64> = task_store()
        .list()
        .into_iter()
        .filter(|t| {
            t.source.is_none()
                && t.agent.is_none()
                && t.parent_task_id.is_none()
                && t.status == TaskStatus::InProgress
        })
        .map(|t| t.id)
        .collect();
    (in_progress.len() == 1).then(|| in_progress[0])
}

/// A roster row per dispatch, keyed by its run (pool task) id.
fn register_subagent_dispatch(run_id: &str, label: &str) {
    task_store().upsert_agent(
        run_id,
        label,
        TaskAgentKind::Subagent,
        TaskAgentPatch {
            role: Some("subagent".into()),
            state: Some(TaskAgentState::Running),
            ..Default::default()
        },
    );
}

fn patch_agent_state(run_id: &str, state: TaskAgentState) {
    task_store().patch_agent(
        run_id,
        TaskAgentPatch {
            state: Some(state),
            activity: Some(String::new()),
            ..Default::default()
        },
    );
}

fn set_status(task_id: u64, status: TaskStatus) {
    task_store().update(
        task_id,
        TaskPatch {
            status: Some(status),
            ..Default::default()
        },
    );
}

/// Mark the dispatch failed unless it already settled (a cancel stays one).
fn mark_dispatch_failed(task_id: u64, run_id: &str) {
    let current = task_store().list().into_iter().find(|t| t.id == task_id);
    if current.is_some_and(|t| !matches!(t.status, TaskStatus::Pending | TaskStatus::InProgress)) {
        return;
    }
    set_status(task_id, TaskStatus::Failed);
    patch_agent_state(run_id, TaskAgentState::Failed);
    crate::live_tree::close(run_id);
}

fn create_dispatch_task(
    call_id: &str,
    summary: &str,
    subagent_type: &str,
    run_id: &str,
    session: Option<&Path>,
) -> u64 {
    task_store()
        .create(
            summary,
            CreateTaskOptions {
                source: Some(TaskSource::Subagent),
                subagent_mode: Some(subagent_type.to_string()),
                agent: Some(run_id.to_string()),
                linked_task_id: linked_todo_id(),
                call: Some(call_id.to_string()),
                session: session.map(Path::to_path_buf),
                ..Default::default()
            },
        )
        .id
}

/// For a `fork: true` agent, fork the parent's session so the subagent
/// inherits its conversation; `None` falls back to a fresh session.
pub fn resolve_fork_session_file(
    fork: Option<bool>,
    parent_session: Option<&Path>,
    cwd: &Path,
) -> Option<PathBuf> {
    if fork != Some(true) {
        return None;
    }
    let parent = parent_session?;
    SessionManager::fork_from(parent, cwd.to_string_lossy(), None)
        .ok()?
        .session_file()
        .map(Path::to_path_buf)
}

pub(crate) fn usage_of(value: Option<&Value>) -> Option<TaskUsage> {
    let usage = value?.as_object()?;
    let num = |k: &str| usage.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    Some(TaskUsage {
        input: num("input"),
        output: num("output"),
        cache_read: num("cacheRead"),
        cache_write: num("cacheWrite"),
        cost: num("cost"),
    })
}

pub(crate) fn parse_status(status: &str) -> Option<TaskStatus> {
    Some(match status {
        "pending" => TaskStatus::Pending,
        "in_progress" => TaskStatus::InProgress,
        "done" => TaskStatus::Done,
        "failed" => TaskStatus::Failed,
        "cancelled" => TaskStatus::Cancelled,
        _ => return None,
    })
}

/// A warm run as the TaskResult the shared finish path consumes.
fn warm_result_to_task_result(warm: &WarmRunResult, agent_type: &str, task_id: u64) -> TaskResult {
    let mut data = Map::new();
    data.insert(
        "summary".into(),
        Value::from(if warm.summary.is_empty() {
            "(subagent returned no output)".to_string()
        } else {
            warm.summary.clone()
        }),
    );
    data.insert("files_changed".into(), json!([]));
    data.insert("confidence".into(), json!(if warm.ok { 1 } else { 0 }));
    data.insert("status".into(), Value::from(warm.status));
    if let Some(usage) = &warm.usage {
        data.insert(
            "usage".into(),
            json!({
                "input": usage.input, "output": usage.output, "cacheRead": usage.cache_read,
                "cacheWrite": usage.cache_write, "cost": usage.cost,
            }),
        );
    }
    TaskResult {
        handled_inline: false,
        agent_type: Some(agent_type.to_string()),
        result: Some(SubagentResult {
            task_id: task_id.to_string(),
            ok: warm.ok,
            exit_code: Some(if warm.ok { 0 } else { 1 }),
            status: Some(if warm.ok {
                ResultStatus::Complete
            } else if warm.status == "cancelled" {
                ResultStatus::Cancelled
            } else {
                ResultStatus::Failed
            }),
            error: warm.error.clone(),
            result_data: Some(data),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// A background dispatch's notification handle.
struct Background {
    task_id: String,
    label: String,
    /// The call's description, shown next to the label.
    description: String,
    /// The dispatching session (its runs are counted in the notification).
    session: Option<String>,
}

impl Background {
    fn named(&self) -> String {
        named(&self.label, Some(&self.description))
    }
}

/// The tool result's `details`. `poolTaskId` is this run's own pool task (the
/// id the task panel keys its agent state by). A resumed run gets a new one:
/// its transcript lives under the original session's task id, which the
/// `resume_task_id` label resolves to.
fn details(
    subagent_type: &str,
    ok: bool,
    error: Option<&str>,
    task_id: u64,
    pool_task_id: Option<&str>,
    background: bool,
) -> Value {
    let mut d = Map::new();
    d.insert("subagent_type".into(), Value::from(subagent_type));
    d.insert("ok".into(), Value::from(ok));
    if let Some(error) = error {
        d.insert("error".into(), Value::from(error));
    }
    d.insert("taskId".into(), Value::from(task_id));
    if let Some(id) = pool_task_id {
        d.insert("poolTaskId".into(), Value::from(id));
    }
    if background {
        d.insert("background".into(), Value::from(true));
    }
    Value::Object(d)
}

/// The line that tells the main model which model a dispatch ran on.
fn model_line(selection: &ModelSelection) -> String {
    let model = match (&selection.model, &selection.alias) {
        (Some(model), Some(alias)) => format!("{alias} ({model})"),
        (Some(model), None) => model.clone(),
        (None, _) => "the default model".into(),
    };
    let mut line = format!("[model: {model}");
    if let Some(effort) = &selection.effort {
        line.push_str(&format!(", effort {}", effort.as_str()));
    }
    if let Some(note) = &selection.note {
        line.push_str(&format!("; {note}"));
    }
    line.push(']');
    line
}

/// The partial update an Agent call emits at dispatch: its pool run's id, so
/// the tool block knows which run is its own (T3.2). A background call has no
/// update channel (its placeholder is its result), so the run is also kept by
/// call id (`live::remember_run`), which the block reads too.
fn announce_run(
    call_id: &str,
    pool_task_id: &str,
    subagent_type: &str,
    on_update: &Option<AgentToolUpdateCallback>,
) {
    crate::live::remember_run(call_id, pool_task_id);
    if let Some(update) = on_update {
        update(AgentToolResult {
            content: Vec::new(),
            details: json!({
                "poolTaskId": pool_task_id,
                "subagent_type": subagent_type,
                "status": "running",
            }),
            terminate: false,
        });
    }
}

/// Update the task panel from a finished dispatch and shape the tool result.
/// A foreground failure is an error; a background one is a notification.
#[allow(clippy::too_many_arguments)]
fn finalize_dispatch_result(
    model_line: &str,
    dispatch: &TaskResult,
    subagent_type: &str,
    run_id: &str,
    task_id: u64,
    resume_label: Option<&str>,
    background: Option<&Background>,
    handoff: &Handoff,
) -> Result<AgentToolResult, ToolError> {
    let result = dispatch.result.as_ref();
    // Every outcome names the label to resume by, when the run left a session.
    let resume_line = resume_label
        .map(|label| format!("\nresume_task_id: {label}"))
        .unwrap_or_default();
    // A retry on the session's model says so; the first attempt's model is
    // otherwise what the line reports.
    let line = if result.and_then(|r| r.used_inherited_model_fallback) == Some(true) {
        format!("{model_line} [retried on the session's model]")
    } else {
        model_line.to_string()
    };
    let data = result.and_then(|r| r.result_data.as_ref());
    let usage = usage_of(data.and_then(|d| d.get("usage")));
    crate::live_tree::place(run_id, data.and_then(|d| d.get("task_tree")));
    crate::live_tree::close(run_id);
    if let Some(usage) = &usage {
        task_store().add_agent_stats(
            run_id,
            AgentStats {
                input: usage.input,
                output: usage.output,
                cost: usage.cost,
            },
        );
    }

    let Some(result) = result.filter(|r| r.ok) else {
        let cancelled = result.and_then(|r| r.status) == Some(ResultStatus::Cancelled);
        let fallback = result.and_then(|r| r.used_inherited_model_fallback) == Some(true);
        task_store().update(
            task_id,
            TaskPatch {
                status: Some(if cancelled {
                    TaskStatus::Cancelled
                } else {
                    TaskStatus::Failed
                }),
                usage,
                note: Some(fallback.then(|| "inherited-model retry failed".to_string())),
                ..Default::default()
            },
        );
        patch_agent_state(
            run_id,
            if cancelled {
                TaskAgentState::Cancelled
            } else {
                TaskAgentState::Failed
            },
        );
        let reason = result.and_then(|r| r.error.clone()).unwrap_or_else(|| {
            match result.and_then(|r| r.status) {
                Some(status) => format!("subagent {}", status.as_str()),
                None => "unknown error".into(),
            }
        });
        if let Some(background) = background {
            let verdict = if cancelled {
                "cancelled ⊗"
            } else {
                "failed ⊗"
            };
            let mut told = details(
                subagent_type,
                false,
                Some(&reason),
                task_id,
                Some(&background.task_id),
                true,
            );
            if subagent_inbox().is_read_in(background.session.as_deref(), &background.task_id) {
                told[hoocode_agent_types::ALREADY_READ] = Value::from(true);
            }
            return Ok(text_result(
                format!(
                    "{} {verdict} — {reason}\n{line}{resume_line}",
                    background.named()
                ),
                told,
            ));
        }
        if cancelled {
            return Err(format!("Subagent ({subagent_type}) cancelled by user.").into());
        }
        let stderr = result.map(|r| r.stderr.trim()).unwrap_or("");
        let stderr = if stderr.is_empty() {
            String::new()
        } else {
            let units: Vec<u16> = stderr.encode_utf16().collect();
            format!(
                "\nstderr: {}",
                String::from_utf16_lossy(&units[units.len().saturating_sub(500)..])
            )
        };
        return Err(format!(
            "Subagent ({subagent_type}) failed: {reason}{stderr}\n{line}{resume_line}"
        )
        .into());
    };

    let fallback_note = (result.used_inherited_model_fallback == Some(true))
        .then(|| "ran on inherited model".to_string());
    task_store().update(
        task_id,
        TaskPatch {
            status: Some(TaskStatus::Done),
            usage,
            note: Some(fallback_note),
            ..Default::default()
        },
    );
    patch_agent_state(run_id, TaskAgentState::Done);
    let mut answer = data
        .and_then(|d| d.get("summary"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("(subagent returned no output)")
        .to_string();
    // A result.json with status "partial" settles as ResultStatus::Partial
    // (pool.rs settle); its session stays resumable.
    let partial = result.status == Some(ResultStatus::Partial);
    if partial {
        if let Some(label) = resume_label {
            answer.push_str(&format!(
                "\n\n[Partial result. To continue this subagent, call Agent again with resume_task_id=\"{label}\".]"
            ));
        }
    }

    if let Some(background) = background {
        let partial_note = if partial {
            " (partial — resume to continue)"
        } else {
            ""
        };
        let outstanding = subagent_inbox()
            .outstanding_in(background.session.as_deref())
            .len();
        let tail = if outstanding > 0 {
            format!(" {outstanding} still running.")
        } else {
            String::new()
        };
        // The report rides in the notification itself, so the main agent
        // does not spend a turn on AgentOutput to read it. The first line is
        // kept as it was: the TUI's notice card is drawn from it alone.
        let report = handoff.report(run_id, &answer, true);
        let session = background.session.as_deref();
        let inbox = subagent_inbox();
        let delivered = inbox.deliver_in(session, &background.task_id, report.path.clone());
        // A report that is merely missing from the inbox was not read.
        let already_read = delivered.is_none() && inbox.is_read_in(session, &background.task_id);
        let body = if !already_read {
            report.text
        } else {
            // An AgentOutput call collected it first: it is already in context.
            format!("(Already read with AgentOutput(\"{}\").)", background.label)
        };
        let text = format!(
            "{} finished ●{partial_note} — {}.{tail}\n{line}{resume_line}\n\n{body}",
            background.named(),
            summarize(&answer),
        );
        let mut told = details(
            subagent_type,
            true,
            None,
            task_id,
            Some(&background.task_id),
            true,
        );
        if already_read {
            told[hoocode_agent_types::ALREADY_READ] = Value::from(true);
        }
        return Ok(text_result(text, told));
    }
    let report = handoff.report(run_id, &answer, false);
    Ok(text_result(
        format!("{line}\n\n{}{resume_line}", report.text),
        details(subagent_type, true, None, task_id, Some(run_id), false),
    ))
}

/// Where and how much of a finished run's report goes back to the caller.
struct Handoff<'a> {
    cwd: &'a Path,
    /// `subagentReportMaxTokens`: past it, the report is cut and the rest
    /// left in a file.
    max_tokens: u64,
}

/// A report as handed back: the text for the tool result, and the file
/// holding it in full when one was written.
struct HandedReport {
    text: String,
    path: Option<String>,
}

/// Characters per token, the usual estimate for English and code.
const CHARS_PER_TOKEN: u64 = 4;

impl Handoff<'_> {
    /// The report for the tool result, cut at about `max_tokens`.
    ///
    /// A background report is always written to `report.md` in the run's
    /// dispatch directory (the notification collects it, so `AgentOutput`
    /// can then only point there). A foreground one is written only when it
    /// is cut. Writing fails quietly: the cut text still says how long the
    /// report was.
    fn report(&self, run_id: &str, answer: &str, always_save: bool) -> HandedReport {
        let cap = usize::try_from(self.max_tokens.saturating_mul(CHARS_PER_TOKEN))
            .unwrap_or(usize::MAX)
            .max(1);
        let cut = cut_report(answer, cap);
        if cut.is_none() && !always_save {
            return HandedReport {
                text: answer.to_string(),
                path: None,
            };
        }
        let path = hoocode_code_paths::dispatch_task_dir(self.cwd, run_id).join("report.md");
        let written = crate::result::write_file_atomic(&path, answer).is_ok();
        let path = written.then(|| path.display().to_string());
        let Some(kept) = cut else {
            return HandedReport {
                text: answer.to_string(),
                path,
            };
        };
        let total = answer.chars().count() as u64 / CHARS_PER_TOKEN;
        let kept_tokens = kept.chars().count() as u64 / CHARS_PER_TOKEN;
        let pointer = match &path {
            Some(path) => format!(
                "[Report cut at about {kept_tokens} of about {total} tokens. The full report is in {path}: Read it for the rest.]"
            ),
            None => format!(
                "[Report cut at about {kept_tokens} of about {total} tokens; the rest could not be saved.]"
            ),
        };
        HandedReport {
            text: format!("{kept}\n\n{pointer}"),
            path,
        }
    }
}

/// The report cut to at most `cap` characters, at the last line break in its
/// last fifth when there is one; `None` when it fits.
fn cut_report(answer: &str, cap: usize) -> Option<&str> {
    let (end, _) = answer.char_indices().nth(cap)?;
    let head = &answer[..end];
    let floor = head.len() - head.len() / 5;
    let end = match head.rfind('\n') {
        Some(i) if i >= floor => i,
        _ => end,
    };
    Some(answer[..end].trim_end())
}

/// Bind a background run's inbox record (reserved at its placeholder, or new).
/// `Err` with the call's result when the run was cancelled while starting: it
/// is not dispatched, and the task panel shows it cancelled.
fn start_background(
    session: Option<&str>,
    run_id: &str,
    label: &str,
    subagent_type: &str,
    summary: &str,
    task_id: u64,
) -> Result<(), AgentToolResult> {
    let rec = subagent_inbox().start_in(session, run_id, label, subagent_type, summary);
    if rec.lifecycle == TaskLifecycle::Running {
        return Ok(());
    }
    set_status(task_id, TaskStatus::Cancelled);
    patch_agent_state(run_id, TaskAgentState::Cancelled);
    let reason = rec
        .error
        .clone()
        .unwrap_or_else(|| "cancelled before it started".into());
    Err(text_result(
        format!("{} cancelled ⊗ — {reason}", rec.named()),
        details(
            subagent_type,
            false,
            Some(&reason),
            task_id,
            Some(run_id),
            true,
        ),
    ))
}

/// How often a run asked to stop is offered to the pool again until the pool
/// holds it (the moments between `start_in` and the dispatch registering it).
const CANCEL_RETRY: Duration = Duration::from_millis(25);

/// The result of a run stopped before the pool ever held it.
fn cancelled_before_start(run_id: &str) -> TaskResult {
    TaskResult {
        task_id: Some(run_id.to_string()),
        result: Some(SubagentResult {
            task_id: run_id.to_string(),
            error: Some("cancelled before it started".into()),
            status: Some(ResultStatus::Cancelled),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Resolves once the run is asked to stop: `AgentOutput(cancel: true)` (the
/// inbox flag) or the call's abort signal. What the warm path selects against.
async fn stop_asked(run_id: &str, signal: Option<AbortSignal>) {
    let inbox = subagent_inbox();
    loop {
        let asked = inbox.cancel_notified();
        tokio::pin!(asked);
        asked.as_mut().enable();
        if inbox.cancel_requested(run_id) {
            return;
        }
        tokio::select! {
            _ = &mut asked => {}
            _ = async {
                match &signal {
                    Some(signal) => signal.cancelled().await,
                    None => std::future::pending().await,
                }
            } => return,
        }
    }
}

/// Run a dispatch, cancelling its run (process tree) when the call aborts, or
/// when `AgentOutput(cancel: true)` asks for it in the inbox. Either can land
/// before the pool holds the run, where `pool.cancel` misses; the cancel is
/// offered again until the pool takes it or the run ends. A run asked to stop
/// before this is called is not started at all.
pub async fn cancel_on_abort<F>(
    pool: &SubagentPool,
    run_id: &str,
    signal: Option<AbortSignal>,
    run: F,
) -> Result<TaskResult, PoolError>
where
    F: std::future::Future<Output = Result<TaskResult, PoolError>>,
{
    let inbox = subagent_inbox();
    if inbox.cancel_requested(run_id) || signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Ok(cancelled_before_start(run_id));
    }
    tokio::pin!(run);
    let mut aborted = false;
    let mut cancelled = false;
    loop {
        let asked = inbox.cancel_notified();
        tokio::pin!(asked);
        asked.as_mut().enable();
        let pending = !cancelled && (aborted || inbox.cancel_requested(run_id));
        if pending && pool.cancel(run_id) {
            cancelled = true;
        }
        let retry = pending && !cancelled;
        let abort = async {
            match &signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            output = &mut run => return output,
            _ = abort, if !aborted => aborted = true,
            _ = &mut asked, if !cancelled && !retry => {}
            _ = tokio::time::sleep(CANCEL_RETRY), if retry => {}
        }
    }
}

/// Block on a future from a tool's (blocking) execute.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(future)),
        Err(_) => hoocode_runtime::block_on_current_thread(future),
    }
}

fn str_param<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// A flag as the model sent it: a JSON bool, or the string "true"/"false"
/// (models often quote booleans). Anything else is unset.
fn lenient_bool(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// The handle a run is resumed by: its label, once the run left a transcript
/// (see [`run_transcript`]). `None` otherwise, so no `resume_task_id` line is
/// offered for a session that does not exist.
fn resumable_label(
    cwd: &Path,
    parent_session: Option<&Path>,
    session_id: &str,
    label: &str,
) -> Option<String> {
    run_transcript(cwd, session_id, parent_session).map(|_| label.to_string())
}

fn task_parameters() -> Value {
    json!({
        "type": "object",
        "required": ["description", "prompt", "subagent_type"],
        "properties": {
            "description": {"type": "string", "description": "A short (3-5 word) description of the task, shown in the task panel."},
            "prompt": {"type": "string", "description": "The full, self-contained task for the subagent. It cannot see this conversation, so include all needed context, files, and constraints."},
            "subagent_type": {"type": "string", "description": "The name of the specialized agent to delegate to. Must be one of the available agents."},
            "model": {"type": "string", "description": "The kind of work this task is, from the system prompt's Models section: look-up, build or hard. Set it in two cases: `hard` when the same task has already failed twice, and the right kind when this is not the agent's usual work. In every other case, and when there is no Models section, leave it out: the subagent then runs on the model the user chose for its work, or on your own. Other model names are not used."},
            "effort": {"type": "string", "enum": ["off", "minimal", "low", "medium", "high", "xhigh", "max"], "description": "Thinking level for the subagent. Leave this out unless the user asked for a level: the one chosen with the model is then used."},
            "background": {"type": "boolean", "description": "Set true to run non-blocking: you get a short notification when it finishes and pull the full result with AgentOutput; set false to wait and get the answer inline. Defaults to background, unless the agent's definition sets background: false."},
            "resume_task_id": {"type": "string", "description": "Optional. To continue a previous subagent run, pass the label from its result's `resume_task_id:` line (e.g. \"explore#1\"). A raw task_id from an earlier Agent or AgentOutput call also works. The subagent resumes with its full prior transcript and `prompt` is your follow-up instruction."}
        }
    })
}

/// After an abort, how long the loop waits for a foreground Agent call's own
/// cancelled result: the child writes it (and flushes its log) before it
/// exits. The shutdown's abort deadline still bounds the wait.
pub const TASK_ABORT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// `createTaskToolDefinition`.
pub fn create_task_tool_definition(cwd: &Path) -> ToolDefinition {
    let foreground_agents = Arc::new(collect_foreground_agent_names(cwd));
    let predicate_agents = foreground_agents.clone();
    let default_cwd = cwd.to_path_buf();
    ToolDefinition { origin: hoocode_code_tool_api::ToolOrigin::BuiltIn, render: None, ordered_start: false, abort_grace: Some(TASK_ABORT_GRACE),
        preflight: None,
        name: TASK_TOOL_NAME.into(),
        label: TASK_TOOL_NAME.into(),
        description: "Delegate a focused task to a specialized subagent that runs as a separate process with its own, fresh context (it cannot see this conversation). Choose one of the available agents (listed in the system prompt) via `subagent_type` and pass everything it needs via `prompt`; the subagent returns only its final answer. Every call starts its own run with its own handle (e.g. \"explore#2\"). A background call's result names that handle next to its description at once; a foreground call names it on its `resume_task_id:` line. Two runs of one agent type are different runs, not duplicates. Before dispatching a task again, check AgentOutput(list: true): it shows every background run with its handle, description and status.".into(),
        prompt_snippet: Some(
            "delegate a self-contained task to a specialized subagent (choose via subagent_type)"
                .into(),
        ),
        prompt_guidelines: Vec::new(),
        parameters: task_parameters(),
        prepare_arguments: None,
        execution_mode: None,
        background: false,
        // A per-call `background` wins; else background, unless the agent opts out.
        background_when: Some(Arc::new(move |call: &AgentToolCall| {
            let subagent_type = call
                .arguments
                .get("subagent_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            runs_in_background(&call.arguments, subagent_type, &predicate_agents)
        })),
        background_placeholder: Some(Arc::new(background_placeholder_text)),
        execute: Arc::new(move |call_id, params, signal, on_update, ctx| {
            let cwd = ctx
                .and_then(|c| c.cwd.clone())
                .unwrap_or_else(|| default_cwd.clone());
            block_on(execute_task(
                params,
                signal,
                ctx.cloned(),
                cwd,
                foreground_agents.clone(),
                call_id,
                on_update,
            ))
        }),
    }
}

/// The Agent call. Takes the label the call's placeholder gave the model (a
/// background call), else a new one. A reserved run that the call never
/// started (refused: unknown agent, delegation, model, effort, provider
/// exhaustion) is settled `failed` with the reason, and the reason names the
/// run, so `AgentOutput("explore#1")` and the follow-up both say what happened.
async fn execute_task(
    params: Value,
    signal: Option<AbortSignal>,
    ctx: Option<ToolContext>,
    cwd: PathBuf,
    foreground_agents: Arc<HashSet<String>>,
    call_id: String,
    on_update: Option<AgentToolUpdateCallback>,
) -> Result<AgentToolResult, ToolError> {
    let subagent_type = str_param(&params, "subagent_type")
        .unwrap_or("")
        .to_string();
    let summary = call_summary(&params);
    let session = session_key(ctx.as_ref());
    let label = subagent_inbox().take_label(&call_id, &subagent_type, &summary, session.as_deref());
    // Whatever happens below (a return, an error, a panic), the run this call
    // was given a handle for does not stay `running` without anyone awaiting it.
    let _guard = AbandonGuard {
        session: session.clone(),
        label: label.clone(),
    };
    let outcome = execute_task_inner(
        params,
        signal,
        ctx,
        cwd,
        foreground_agents,
        call_id,
        on_update,
        label.clone(),
        session.clone(),
    )
    .await;
    let Some(reserved) = subagent_inbox().reserved(session.as_deref(), &label) else {
        return outcome;
    };
    // Still reserved: the call returned before it started its run.
    let name = named(&label, reserved.description.as_deref());
    if reserved.lifecycle != TaskLifecycle::Running {
        // Cancelled while starting: say so, not that it failed.
        let reason = reserved
            .error
            .clone()
            .unwrap_or_else(|| "cancelled before it started".into());
        return Ok(text_result(
            format!("{name} {} ⊗ — {reason}", reserved.lifecycle.as_str()),
            details(&subagent_type, false, Some(&reason), 0, None, true),
        ));
    }
    match outcome {
        Err(error) => {
            let reason = error.to_string();
            subagent_inbox().fail_reserved(session.as_deref(), &label, &reason);
            Err(format!("{name} failed ⊗ — {reason}").into())
        }
        Ok(mut result) => {
            let reason = result
                .content
                .iter()
                .find_map(|c| match c {
                    Content::Text(t) => Some(t.text.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "not dispatched".into());
            subagent_inbox().fail_reserved(session.as_deref(), &label, &reason);
            result.content = vec![Content::text(format!("{name} failed ⊗ — {reason}"))];
            Ok(result)
        }
    }
}

/// Settles a call's run as failed if the call ends (or panics) while the run
/// is still listed as running: nobody is awaiting it any more.
struct AbandonGuard {
    session: Option<String>,
    label: String,
}

impl Drop for AbandonGuard {
    fn drop(&mut self) {
        subagent_inbox().settle_abandoned(self.session.as_deref(), &self.label);
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_task_inner(
    params: Value,
    signal: Option<AbortSignal>,
    ctx: Option<ToolContext>,
    cwd: PathBuf,
    foreground_agents: Arc<HashSet<String>>,
    call_id: String,
    on_update: Option<AgentToolUpdateCallback>,
    label: String,
    session: Option<String>,
) -> Result<AgentToolResult, ToolError> {
    let subagent_type = str_param(&params, "subagent_type")
        .unwrap_or("")
        .to_string();
    let prompt = str_param(&params, "prompt").unwrap_or("").to_string();
    let summary = call_summary(&params);
    let available: Vec<Model> = ctx
        .as_ref()
        .map(|c| c.available_models.clone())
        .unwrap_or_default();
    let model = ctx.as_ref().and_then(|c| c.model.clone());
    // The dispatching session: its subagents' transcripts go under it.
    let parent_session = ctx.as_ref().and_then(|c| c.session_file.clone());
    let pool = get_subagent_pool(&cwd, &available);
    let ask = str_param(&params, "model")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let effort = str_param(&params, "effort")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if let Some(raw) = &effort {
        if hoocode_code_models::parse_thinking_level(raw).is_none() {
            return Err(format!(
                "Unknown effort \"{raw}\". Use one of: off, minimal, low, medium, high, xhigh, max."
            )
            .into());
        }
    }
    // Pre-flight: the inherited provider just exhausted its quota; a subagent
    // on the same provider would fail too.
    if let Some(provider) = model.as_ref().map(|m| m.provider.clone()) {
        if let Some(exhaustion) = get_provider_exhaustion(&provider) {
            let run_id = new_dispatch_task_id();
            let task_id = create_dispatch_task(
                &call_id,
                &summary,
                &subagent_type,
                &run_id,
                parent_session.as_deref(),
            );
            register_subagent_dispatch(&run_id, &label);
            task_store().update(
                task_id,
                TaskPatch {
                    status: Some(TaskStatus::Failed),
                    note: Some(Some(format!("{provider} exhausted"))),
                    ..Default::default()
                },
            );
            task_store().patch_agent(
                &run_id,
                TaskAgentPatch {
                    state: Some(TaskAgentState::Failed),
                    ..Default::default()
                },
            );
            return Ok(text_result(
                format!(
                    "Did not dispatch subagent \"{subagent_type}\": the \"{provider}\" provider appears exhausted or rate-limited (this session just failed with: {}). Subagents run on the same provider, so dispatching would fail too. Wait for the quota to reset or switch model/provider, then retry — or complete the work directly in this session.",
                    exhaustion.message
                ),
                details(&subagent_type, false, None, task_id, None, false),
            ));
        }
    }

    // Scoped delegation (`delegate: <types>`); the root is unrestricted.
    if !is_delegate_allowed(&subagent_type, &ProcessEnv) {
        let allowed = delegate_allow_list(&ProcessEnv)
            .map(|l| l.join(", "))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "(none)".into());
        return Err(format!(
            "This agent may not delegate to \"{subagent_type}\". Allowed subagent types: {allowed}."
        )
        .into());
    }

    // `provider/id`: the scope and the category match on that form.
    let model_ref = model.as_ref().map(|m| format!("{}/{}", m.provider, m.id));
    let provider = model.as_ref().map(|m| m.provider.clone());
    // Which model the dispatch runs on, decided once here so the result can
    // say so. An ask that cannot be used is refused before anything is created.
    let selection = pool.select_model(
        &subagent_type,
        &ModelRequest {
            ask: ask.clone(),
            effort: effort.clone(),
            pin: None,
            inherited: model_ref.clone(),
            tier_base: None,
        },
    );
    let model_line = model_line(&selection);

    // Resume: continue a previous subagent with its persisted transcript.
    if let Some(resume_id) = str_param(&params, "resume_task_id")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // The model names a label (`explore#4`); the session lives under the
        // original pool task id. A raw task id is accepted too.
        let bound = subagent_inbox().session_id_for_in(session.as_deref(), resume_id);
        if bound.is_none() && subagent_inbox().is_earlier_run(session.as_deref(), resume_id) {
            return Err(format!(
                "{resume_id} ran in an earlier process; its handle cannot be resumed from this one. Dispatch a new run with the context it needs."
            )
            .into());
        }
        let session_id = bound.unwrap_or_else(|| resume_id.to_string());
        let run_id = new_dispatch_task_id();
        // This run continues the same session, so its label resumes that session too.
        subagent_inbox().bind_label_in(session.as_deref(), &label, &session_id);
        let task_id = create_dispatch_task(
            &call_id,
            &summary,
            &subagent_type,
            &run_id,
            parent_session.as_deref(),
        );
        register_subagent_dispatch(&run_id, &label);
        set_status(task_id, TaskStatus::InProgress);
        announce_run(&call_id, &run_id, &subagent_type, &on_update);
        // A background resume is pulled with AgentOutput, so it needs an inbox record.
        let is_background = runs_in_background(&params, &subagent_type, &foreground_agents);
        if is_background {
            subagent_inbox().observe(&pool);
            if let Err(cancelled) = start_background(
                session.as_deref(),
                &run_id,
                &label,
                &subagent_type,
                &summary,
                task_id,
            ) {
                return Ok(cancelled);
            }
        }
        // Keyed by the run's own id, as `start_background` and `finish` are,
        // so the notification is delivered (or found already read) as a fresh
        // background run's is.
        let background = is_background.then(|| Background {
            task_id: run_id.clone(),
            label: label.clone(),
            description: summary.clone(),
            session: session.clone(),
        });
        let outcome = cancel_on_abort(
            &pool,
            &run_id,
            signal,
            pool.resume(
                &session_id,
                &prompt,
                DispatchOptions {
                    model: ask.clone(),
                    inherited_model: model_ref.clone(),
                    effort: effort.clone(),
                    provider,
                    task_id: Some(run_id.clone()),
                    parent_session_file: parent_session.clone(),
                    background: Some(is_background),
                    ..Default::default()
                },
            ),
        )
        .await;
        return match outcome {
            Ok(dispatch) => {
                subagent_inbox().finish(&run_id, &dispatch);
                finalize_dispatch_result(
                    &model_line,
                    &dispatch,
                    &subagent_type,
                    &run_id,
                    task_id,
                    resumable_label(&cwd, parent_session.as_deref(), &session_id, &label)
                        .as_deref(),
                    background.as_ref(),
                    &Handoff {
                        cwd: &cwd,
                        max_tokens: pool.report_max_tokens(),
                    },
                )
            }
            Err(error) => {
                mark_dispatch_failed(task_id, &run_id);
                subagent_inbox().fail(&run_id, &error.0, TaskLifecycle::Failed);
                if is_background {
                    // Already answered by a placeholder: a notification, not an error.
                    let name = named(&label, Some(&summary));
                    return Ok(text_result(
                        format!("{name} failed ⊗ — {}", error.0),
                        details(
                            &subagent_type,
                            false,
                            Some(&error.0),
                            task_id,
                            Some(&run_id),
                            true,
                        ),
                    ));
                }
                Err(error.0.into())
            }
        };
    }

    // The model already chose the agent: validate it against the registry.
    let registry = load_agent_registry(&LoadAgentRegistryOptions::new(cwd.to_string_lossy()));
    let Some(def) = registry.get(&subagent_type).cloned() else {
        let available = registry
            .list()
            .iter()
            .map(|a| a.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let available = if available.is_empty() {
            "(none)".into()
        } else {
            available
        };
        return Err(format!(
            "Unknown subagent_type: \"{subagent_type}\". Available agents: {available}."
        )
        .into());
    };

    let pool_task_id = new_dispatch_task_id();
    // The label is what the model sees; it resumes this run's session.
    subagent_inbox().bind_label_in(session.as_deref(), &label, &pool_task_id);
    let task_id = create_dispatch_task(
        &call_id,
        &summary,
        &subagent_type,
        &pool_task_id,
        parent_session.as_deref(),
    );
    register_subagent_dispatch(&pool_task_id, &label);
    set_status(task_id, TaskStatus::InProgress);
    announce_run(&call_id, &pool_task_id, &subagent_type, &on_update);
    // Fork agents inherit the parent's conversation via a forked session.
    let fork_session_file = if def.fork == Some(true) {
        resolve_fork_session_file(
            def.fork,
            ctx.as_ref().and_then(|c| c.session_file.as_deref()),
            &cwd,
        )
    } else {
        None
    };
    let is_background = runs_in_background(&params, &subagent_type, &foreground_agents);
    let warm_options = WarmDispatchOptions {
        agent_type: subagent_type.clone(),
        cwd: cwd.clone(),
        model: ask.clone(),
        provider: provider.clone(),
        inherited_model: model_ref.clone(),
        effort: effort.clone(),
    };
    let progress: WarmProgressCallback = {
        let run_id = pool_task_id.clone();
        Arc::new(move |activity: &str| {
            task_store().patch_agent(
                &run_id,
                TaskAgentPatch {
                    activity: Some(activity.to_string()),
                    ..Default::default()
                },
            );
        })
    };
    let dispatch_options = DispatchOptions {
        force_agent: Some(subagent_type.clone()),
        model: ask.clone(),
        // The parent's own model: the default when nothing is asked, and where
        // the inherited-model fallback runs.
        inherited_model: model_ref.clone(),
        effort: effort.clone(),
        provider: provider.clone(),
        session_file: fork_session_file.clone(),
        parent_session_file: parent_session.clone(),
        task_id: Some(pool_task_id.clone()),
        background: Some(is_background),
    };
    // A warm worker asks nobody, so a session whose own rules can be stricter than the config
    // (an app-server thread) starts a process for every run.
    let asks_about_all = std::env::var_os(hoocode_code_permissions::CONFIRM_ALL_ENV).is_some();
    let use_warm =
        warm_subagents_enabled(&ProcessEnv) && fork_session_file.is_none() && !asks_about_all;

    if is_background {
        // Notify-and-pull: the body stays in the inbox.
        subagent_inbox().observe(&pool);
        if let Err(cancelled) = start_background(
            session.as_deref(),
            &pool_task_id,
            &label,
            &subagent_type,
            &summary,
            task_id,
        ) {
            return Ok(cancelled);
        }
        let background = Background {
            task_id: pool_task_id.clone(),
            label: label.clone(),
            description: summary.clone(),
            session: session.clone(),
        };
        if use_warm {
            let warm = get_warm_subagent_pool(&cwd, &available);
            if warm.is_poolable(&subagent_type) {
                match warm
                    .dispatch_cancellable(
                        &prompt,
                        &warm_options,
                        Some(progress.clone()),
                        stop_asked(&pool_task_id, signal.clone()),
                    )
                    .await
                {
                    Ok(warm_result) => {
                        let dispatch =
                            warm_result_to_task_result(&warm_result, &subagent_type, task_id);
                        subagent_inbox().finish(&pool_task_id, &dispatch);
                        return finalize_dispatch_result(
                            &model_line,
                            &dispatch,
                            &subagent_type,
                            &pool_task_id,
                            task_id,
                            resumable_label(&cwd, parent_session.as_deref(), &pool_task_id, &label)
                                .as_deref(),
                            Some(&background),
                            &Handoff {
                                cwd: &cwd,
                                max_tokens: pool.report_max_tokens(),
                            },
                        );
                    }
                    Err(error) => agent_log(&format!(
                        "[WARM] {subagent_type} fell back to cold spawn: {error}"
                    )),
                }
            }
        }
        let outcome = cancel_on_abort(
            &pool,
            &pool_task_id,
            signal,
            pool.dispatch(&prompt, dispatch_options),
        )
        .await;
        return match outcome {
            Ok(dispatch) => {
                subagent_inbox().finish(&pool_task_id, &dispatch);
                finalize_dispatch_result(
                    &model_line,
                    &dispatch,
                    &subagent_type,
                    &pool_task_id,
                    task_id,
                    resumable_label(&cwd, parent_session.as_deref(), &pool_task_id, &label)
                        .as_deref(),
                    Some(&background),
                    &Handoff {
                        cwd: &cwd,
                        max_tokens: pool.report_max_tokens(),
                    },
                )
            }
            Err(error) => {
                let reason = error.0;
                mark_dispatch_failed(task_id, &pool_task_id);
                subagent_inbox().fail(&pool_task_id, &reason, TaskLifecycle::Failed);
                // Already answered by a placeholder: a notification, not an error.
                Ok(text_result(
                    format!("{} failed ⊗ — {reason}", background.named()),
                    details(
                        &subagent_type,
                        false,
                        Some(&reason),
                        task_id,
                        Some(&pool_task_id),
                        true,
                    ),
                ))
            }
        };
    }

    // Warm path for a foreground dispatch; infra failures fall back to cold.
    if use_warm {
        let warm = get_warm_subagent_pool(&cwd, &available);
        if warm.is_poolable(&subagent_type) {
            match warm
                .dispatch_cancellable(
                    &prompt,
                    &warm_options,
                    Some(progress),
                    stop_asked(&pool_task_id, signal.clone()),
                )
                .await
            {
                Ok(warm_result) => {
                    let dispatch =
                        warm_result_to_task_result(&warm_result, &subagent_type, task_id);
                    return finalize_dispatch_result(
                        &model_line,
                        &dispatch,
                        &subagent_type,
                        &pool_task_id,
                        task_id,
                        resumable_label(&cwd, parent_session.as_deref(), &pool_task_id, &label)
                            .as_deref(),
                        None,
                        &Handoff {
                            cwd: &cwd,
                            max_tokens: pool.report_max_tokens(),
                        },
                    );
                }
                Err(error) => agent_log(&format!(
                    "[WARM] {subagent_type} fell back to cold spawn: {error}"
                )),
            }
        }
    }

    // Foreground: block and return the full answer inline.
    let outcome = cancel_on_abort(
        &pool,
        &pool_task_id,
        signal,
        pool.dispatch(&prompt, dispatch_options),
    )
    .await;
    match outcome {
        Ok(dispatch) => finalize_dispatch_result(
            &model_line,
            &dispatch,
            &subagent_type,
            &pool_task_id,
            task_id,
            resumable_label(&cwd, parent_session.as_deref(), &pool_task_id, &label).as_deref(),
            None,
            &Handoff {
                cwd: &cwd,
                max_tokens: pool.report_max_tokens(),
            },
        ),
        Err(error) => {
            mark_dispatch_failed(task_id, &pool_task_id);
            Err(error.0.into())
        }
    }
}

// ---------------------------------------------------------------------------
// AgentOutput
// ---------------------------------------------------------------------------

/// How long a record has run (so far, or until it settled).
fn record_elapsed(rec: &InboxRecord) -> String {
    let end = rec.ended_at.unwrap_or_else(now_ms);
    format_duration_secs(end.saturating_sub(rec.started_at) as f64 / 1000.0)
}

fn output_details(
    task_id: Option<&str>,
    status: &str,
    ok: bool,
    outstanding: Option<usize>,
) -> Value {
    let mut d = Map::new();
    if let Some(id) = task_id {
        d.insert("task_id".into(), Value::from(id));
    }
    d.insert("status".into(), Value::from(status));
    d.insert("ok".into(), Value::from(ok));
    if let Some(n) = outstanding {
        d.insert("outstanding".into(), Value::from(n));
    }
    Value::Object(d)
}

/// Every known background subagent: status and activity, no bodies.
fn format_task_roster(session: Option<&str>) -> AgentToolResult {
    let inbox = subagent_inbox();
    let all = inbox.list_in(session);
    let outstanding = inbox.outstanding_in(session).len();
    if all.is_empty() {
        return text_result(
            "No background subagents have been dispatched.",
            output_details(None, "empty", true, Some(0)),
        );
    }
    let lines: Vec<String> = all
        .iter()
        .map(|r| {
            let when = record_elapsed(r);
            let summary = r.summary_line.as_deref().unwrap_or("");
            let name = r.named();
            match r.lifecycle {
                TaskLifecycle::Running => format!(
                    "- {name}  running  {when}{}",
                    r.last_activity
                        .as_deref()
                        .filter(|a| !a.is_empty())
                        .map(|a| format!("  · {a}"))
                        .unwrap_or_default()
                ),
                TaskLifecycle::Done => {
                    format!("- {name}  done (uncollected)  {when} — {summary}")
                }
                TaskLifecycle::Collected => format!("- {name}  collected  {when} — {summary}"),
                TaskLifecycle::Cancelled => format!(
                    "- {name}  cancelled ⊗  — {}",
                    r.error.as_deref().unwrap_or("cancelled by user")
                ),
                other => format!(
                    "- {name}  {} ⊗  — {}",
                    other.as_str(),
                    r.error.as_deref().unwrap_or("unknown error")
                ),
            }
        })
        .collect();
    let header = format!(
        "{} background subagent{} ({outstanding} running):",
        all.len(),
        if all.len() == 1 { "" } else { "s" }
    );
    let hint = if all.iter().any(|r| r.lifecycle == TaskLifecycle::Done) {
        "\nRead a finished one with AgentOutput(\"<label>\")."
    } else {
        ""
    };
    text_result(
        format!("{header}\n{}{hint}", lines.join("\n")),
        output_details(None, "list", true, Some(outstanding)),
    )
}

fn task_output_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "task_id": {"type": "string", "description": "Handle of a background subagent — its task_id or friendly label (e.g. \"explore#1\") from an Agent notification. Omit (or set list:true) to see every background task."},
            "list": {"type": "boolean", "description": "List all background subagents with their status (running/done/failed/cancelled) and current activity. No result bodies are returned."},
            "wait": {"type": "boolean", "description": "Block until the named task finishes — or, with no task_id, until all outstanding subagents finish (a swarm barrier) — before returning. Bounded by timeout_ms."},
            "timeout_ms": {"type": "number", "description": "Maximum time to block in wait mode, in milliseconds (default 300000, or the subagentWaitTimeoutSeconds setting / HOOCODE_SUBAGENT_WAIT_TIMEOUT_MS)."},
            "cancel": {"type": "boolean", "description": "Stop the named running subagent (kills its process); requires task_id. Use when its result is no longer needed."}
        }
    })
}

/// `createTaskOutputToolDefinition`.
pub fn create_task_output_tool_definition() -> ToolDefinition {
    ToolDefinition { origin: hoocode_code_tool_api::ToolOrigin::BuiltIn, render: None, ordered_start: false, abort_grace: None,
        preflight: None,
        name: TASK_OUTPUT_TOOL_NAME.into(),
        label: TASK_OUTPUT_TOOL_NAME.into(),
        description: [
            "Check on background subagents dispatched via Agent, and pull their results.",
            "Pass a task_id/label (e.g. \"explore#1\") to read a finished subagent's full result, or to see its status while it runs.",
            "Set list:true (or omit task_id) to list every background subagent with its handle, description, status and current activity. Check it before dispatching a task again or cancelling: two runs of one agent type with different descriptions are not duplicates.",
            "Set wait:true to block until that task finishes — or, with no task_id, until all outstanding subagents finish (a swarm barrier).",
            "A long run can take up to the subagent deadline (4 hours by default): poll it by task_id, and set cancel:true with a task_id to stop one whose result you no longer need. A cancel stops exactly the run its handle names and says which one it stopped.",
            "It never errors on a valid handle: a running task reports status, a finished one returns its result, an already-read one says so.",
        ]
        .join("\n"),
        prompt_snippet: Some(
            "check status / list / collect the results of background subagents (handles like explore#1)".into(),
        ),
        prompt_guidelines: Vec::new(),
        parameters: task_output_parameters(),
        prepare_arguments: None,
        execution_mode: None,
        background: false,
        background_when: None,
        background_placeholder: None,
        execute: Arc::new(|_id, params, signal, _on_update, ctx| {
            let ctx = ctx.cloned();
            block_on(execute_task_output(params, ctx, signal))
        }),
    }
}

/// Whether `handle` is the id of a background Shell job (`job-3`).
fn is_shell_job_id(handle: &str) -> bool {
    handle
        .strip_prefix("job-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

async fn execute_task_output(
    params: Value,
    ctx: Option<ToolContext>,
    signal: Option<AbortSignal>,
) -> Result<AgentToolResult, ToolError> {
    let handle = str_param(&params, "task_id")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    // `Shell` with run_in_background hands out job-N ids: those are read with
    // ShellOutput, not here.
    if let Some(id) = handle.as_deref().filter(|h| is_shell_job_id(h)) {
        return Err(format!(
            "{id} is a background Shell job, not a subagent. Use ShellOutput (or ShellKill to stop it)."
        )
        .into());
    }
    if params.get("cancel").and_then(Value::as_bool) == Some(true) {
        return cancel_background_task(handle.as_deref(), &params, ctx.as_ref(), signal).await;
    }
    Ok(read_background_task(params, ctx, handle).await)
}

/// The answer for a handle the inbox does not hold: a run of an earlier
/// process (a resumed session), or an unknown handle.
fn unknown_handle(session: Option<&str>, handle: &str) -> String {
    if subagent_inbox().is_other_sessions_run(session, handle) {
        format!(
            "{handle} belongs to another session or an earlier process, not this conversation; it cannot be read or cancelled from here."
        )
    } else if subagent_inbox().is_earlier_run(session, handle) {
        format!(
            "{handle} ran in an earlier process and is not running now. Its result, if it finished, is earlier in this conversation; it cannot be cancelled or read from here."
        )
    } else {
        format!(
            "No background task \"{handle}\". Call AgentOutput with list:true to see active tasks."
        )
    }
}

/// How long a cancel the pool could not take at once waits for the run to
/// settle, so the answer says what really happened to it.
const CANCEL_SETTLE_WAIT: Duration = Duration::from_secs(10);

/// `AgentOutput(task_id, cancel: true)`: stop a background subagent, by the
/// exact handle (task id or label) of this session's run. A run still
/// starting never starts. A cold run's process tree is killed at once. A run
/// the cold pool does not hold (a warm worker, or a cold run in the moments
/// before the pool registered it) is stopped by the execute awaiting it,
/// which watches the inbox's cancel flag; the answer waits for it to settle
/// and reports what it settled as. Errors on a missing or unknown handle, and
/// when combined with `wait` or `list`.
async fn cancel_background_task(
    handle: Option<&str>,
    params: &Value,
    ctx: Option<&ToolContext>,
    signal: Option<AbortSignal>,
) -> Result<AgentToolResult, ToolError> {
    if params.get("wait").and_then(Value::as_bool) == Some(true)
        || params.get("list").and_then(Value::as_bool) == Some(true)
    {
        return Err("AgentOutput with cancel:true cannot be combined with wait or list.".into());
    }
    let Some(handle) = handle else {
        return Err(
            "AgentOutput with cancel:true needs a task_id, e.g. AgentOutput(\"explore#1\", cancel: true).".into(),
        );
    };
    let session = session_key(ctx);
    let cwd = ctx.and_then(|c| c.cwd.clone());
    let Some(ask) = subagent_inbox().request_cancel(session.as_deref(), handle) else {
        return Err(unknown_handle(session.as_deref(), handle).into());
    };
    let already = |rec: &InboxRecord| {
        text_result(
            format!(
                "{} already finished ({}); nothing was cancelled.",
                rec.named(),
                rec.lifecycle.as_str()
            ),
            output_details(Some(handle), rec.lifecycle.as_str(), true, None),
        )
    };
    let rec = match ask {
        CancelAsk::Settled(rec) => return Ok(already(&rec)),
        CancelAsk::BeforeStart(rec) => {
            subagent_inbox().mark_read(&rec.task_id);
            return Ok(text_result(
                format!(
                    "Cancelled {} before it started. Only this run was stopped.",
                    rec.named()
                ),
                output_details(Some(handle), "cancelled", true, None),
            ));
        }
        CancelAsk::Running(rec) => rec,
    };
    let cancelled = |rec: &InboxRecord| {
        subagent_inbox().mark_read(&rec.task_id);
        text_result(
            format!("Cancelled {}. Only this run was stopped.", rec.named()),
            output_details(Some(handle), "cancelled", true, None),
        )
    };
    let cwd = cwd.ok_or("AgentOutput with cancel:true needs a working directory.")?;
    let models = ctx.map(|c| c.available_models.clone()).unwrap_or_default();
    if get_subagent_pool(&cwd, &models).cancel(&rec.task_id) {
        return Ok(cancelled(&rec));
    }
    // Not in the cold pool: its execute stops it on the flag. Report what it
    // settles as, not what we hope.
    // Esc on this AgentOutput call ends the wait (the cancel itself stands).
    let run_id = rec.task_id.clone();
    let wait = subagent_inbox().wait_for_in(Some(session.as_deref()), &run_id, CANCEL_SETTLE_WAIT);
    let settled = tokio::select! {
        settled = wait => settled.unwrap_or(rec),
        _ = async {
            match &signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        } => subagent_inbox().get(&run_id).unwrap_or(rec),
    };
    Ok(match settled.lifecycle {
        TaskLifecycle::Cancelled => cancelled(&settled),
        TaskLifecycle::Running => text_result(
            format!(
                "Asked {} to stop; it has not stopped yet. Check it with AgentOutput(\"{}\").",
                settled.named(),
                settled.label
            ),
            output_details(Some(handle), "running", true, None),
        ),
        _ => already(&settled),
    })
}

async fn read_background_task(
    params: Value,
    ctx: Option<ToolContext>,
    handle: Option<String>,
) -> AgentToolResult {
    // Wire the inbox to the pool's progress stream for live activity.
    if let Some(cwd) = ctx.as_ref().and_then(|c| c.cwd.clone()) {
        let models = ctx
            .as_ref()
            .map(|c| c.available_models.clone())
            .unwrap_or_default();
        subagent_inbox().observe(&get_subagent_pool(&cwd, &models));
    }
    let inbox = subagent_inbox();
    let session = session_key(ctx.as_ref());
    let scope = session.as_deref();
    // Before answering anything about a handle: a record the pool has already
    // forgotten is reconciled here, so a lost settle event cannot leave the
    // model (or the task panel) looking at a run that finished or died long ago.
    if let Some(cwd) = ctx.as_ref().and_then(|c| c.cwd.clone()) {
        let models = ctx
            .as_ref()
            .map(|c| c.available_models.clone())
            .unwrap_or_default();
        let pool = get_subagent_pool(&cwd, &models);
        inbox.reconcile(
            |task_id| {
                matches!(
                    pool.get_status(task_id),
                    PoolTaskStatus::Running | PoolTaskStatus::Queued
                )
            },
            pool.max_run_budget_ms().saturating_add(RECONCILE_SLACK_MS),
        );
    }
    let list = params.get("list").and_then(Value::as_bool) == Some(true);
    let mut read = None;
    if params.get("wait").and_then(Value::as_bool) == Some(true) {
        // The pool's resolved wait default (`subagentWaitTimeoutSeconds` or
        // its env), else the crate default when there is no working directory.
        let default_wait_ms = ctx
            .as_ref()
            .and_then(|c| c.cwd.clone())
            .map(|cwd| {
                let models = ctx
                    .as_ref()
                    .map(|c| c.available_models.clone())
                    .unwrap_or_default();
                get_subagent_pool(&cwd, &models).wait_timeout_ms()
            })
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS);
        let timeout = Duration::from_millis(
            params
                .get("timeout_ms")
                .and_then(Value::as_f64)
                .map(|n| n.max(0.0) as u64)
                .unwrap_or(default_wait_ms),
        );
        match handle.as_deref() {
            Some(handle) if list => {
                inbox.wait_for_in(Some(scope), handle, timeout).await;
            }
            Some(handle) => read = inbox.wait_and_read_in(scope, handle, timeout).await,
            None => inbox.wait_for_all_in(Some(scope), timeout).await,
        }
    }

    let Some(handle) = handle.filter(|_| !list) else {
        return format_task_roster(scope);
    };

    let Some((rec, report)) = read.or_else(|| inbox.read_in(scope, &handle)) else {
        return text_result(
            unknown_handle(scope, &handle),
            output_details(Some(&handle), "unknown", false, None),
        );
    };
    // The run's own id, so a UI can find this run (a label is per session).
    let mut result = describe_record(&rec, &handle, report);
    if let Value::Object(details) = &mut result.details {
        details.insert("runId".into(), Value::from(rec.task_id.clone()));
    }
    result
}

/// The answer about one run of this session.
fn describe_record(rec: &InboxRecord, handle: &str, report: Option<String>) -> AgentToolResult {
    let handle = handle.to_string();
    match rec.lifecycle {
        TaskLifecycle::Running => {
            let activity = rec
                .last_activity
                .as_deref()
                .filter(|a| !a.is_empty())
                .map(|a| format!(" (currently: {a})"))
                .unwrap_or_default();
            text_result(
                format!(
                    "{} is still running — {} elapsed{activity}. Call AgentOutput again, or with wait:true to block until it finishes.",
                    rec.named(),
                    record_elapsed(rec)
                ),
                output_details(Some(&handle), "running", true, None),
            )
        }
        TaskLifecycle::Done => {
            let body = report
                .or(rec.summary_line.clone())
                .unwrap_or_else(|| "(subagent returned no output)".into());
            text_result(body, output_details(Some(&handle), "done", true, None))
        }
        TaskLifecycle::Collected => text_result(
            format!(
                "{} was already delivered — {}.{}",
                rec.named(),
                rec.summary_line.as_deref().unwrap_or("(no summary kept)"),
                rec.report_path
                    .as_deref()
                    .map(|path| format!(" The full report is in {path}."))
                    .unwrap_or_default()
            ),
            output_details(Some(&handle), "collected", true, None),
        ),
        other => {
            // One mark for failed and cancelled, from the shared glyph set
            // (`hoocode-tui-glyphs`): the lifecycle word says which.
            let glyph = "⊗";
            text_result(
                format!(
                    "{} {} {glyph} — {}.",
                    rec.named(),
                    other.as_str(),
                    rec.error.as_deref().unwrap_or("unknown error")
                ),
                output_details(Some(&handle), other.as_str(), false, None),
            )
        }
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::{cut_report, Handoff};

    #[test]
    fn a_report_that_fits_is_not_cut() {
        assert_eq!(cut_report("short", 100), None);
        assert_eq!(cut_report("12345", 5), None);
    }

    #[test]
    fn a_long_report_is_cut_at_a_late_line_break_or_at_the_cap() {
        let text = format!("{}\n{}", "a".repeat(90), "b".repeat(50));
        assert_eq!(cut_report(&text, 100), Some("a".repeat(90).as_str()));
        // A line break early in the text is not used: too much would be lost.
        let text = format!("{}\n{}", "a".repeat(10), "b".repeat(200));
        assert_eq!(cut_report(&text, 100).unwrap().chars().count(), 100);
        // Cut on a character, never inside one.
        let text = "é".repeat(300);
        assert_eq!(cut_report(&text, 100).unwrap().chars().count(), 100);
    }

    #[test]
    fn a_cut_report_points_to_the_full_text_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let handoff = Handoff {
            cwd: dir.path(),
            max_tokens: 10,
        };
        let answer = "line one is here\n".repeat(20);
        let report = handoff.report("dispatch-x", &answer, false);
        let path = report.path.unwrap();
        assert!(report.text.len() < answer.len());
        assert!(report
            .text
            .contains(&format!("The full report is in {path}")));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), answer);
        // A short foreground report is handed back whole, with no file.
        let report = handoff.report("dispatch-y", "short", false);
        assert_eq!(report.text, "short");
        assert!(report.path.is_none());
        // A short background report is saved too.
        let report = handoff.report("dispatch-z", "short", true);
        assert_eq!(report.text, "short");
        assert!(report.path.is_some());
    }
}

#[cfg(test)]
mod resume_notice_tests {
    use super::{finalize_dispatch_result, Background, Handoff};
    use crate::inbox::subagent_inbox;
    use crate::pool::{ResultStatus, SubagentResult, TaskResult};
    use serde_json::json;

    fn done(run_id: &str, summary: &str) -> TaskResult {
        TaskResult {
            task_id: Some(run_id.into()),
            agent_type: Some("general-purpose".into()),
            result: Some(SubagentResult {
                task_id: run_id.into(),
                ok: true,
                exit_code: Some(0),
                status: Some(ResultStatus::Complete),
                result_data: json!({"summary": summary, "status": "complete"})
                    .as_object()
                    .cloned(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// A background resume's notice is shaped as a fresh background run's:
    /// the glance first line, and the report once — or "already read" when an
    /// AgentOutput collected it first.
    #[test]
    fn a_background_resume_is_notified_like_a_fresh_background_run() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_path_buf();
        let inbox = subagent_inbox();
        let handoff = Handoff {
            cwd: &cwd,
            max_tokens: 10_000,
        };
        let notify = |run_id: &str, label: &str, collect_first: bool| {
            inbox.start(run_id, label, "general-purpose", "Go on");
            inbox.finish(run_id, &done(run_id, "Mapped the crate"));
            if collect_first {
                assert!(inbox.collect(label).is_some());
            }
            let background = Background {
                task_id: run_id.into(),
                label: label.into(),
                description: "Go on".into(),
                session: None,
            };
            let result = finalize_dispatch_result(
                "[model: mock-model]",
                &done(run_id, "Mapped the crate"),
                "general-purpose",
                run_id,
                0,
                Some(label),
                Some(&background),
                &handoff,
            )
            .unwrap();
            let already_read = result.details.get(hoocode_agent_types::ALREADY_READ);
            assert_eq!(already_read.is_some(), collect_first);
            match &result.content[0] {
                hoocode_ai_types::Content::Text(t) => t.text.clone(),
                other => panic!("{other:?}"),
            }
        };

        let text = notify("resume-notice-run-a", "general-purpose#8", false);
        assert_eq!(
            text,
            "general-purpose#8 (\"Go on\") finished ● — Mapped the crate.\n[model: mock-model]\nresume_task_id: general-purpose#8\n\nMapped the crate"
        );

        let text = notify("resume-notice-run-b", "general-purpose#9", true);
        assert!(
            text.starts_with("general-purpose#9 (\"Go on\") finished ● — Mapped the crate.\n"),
            "{text}"
        );
        assert!(
            text.ends_with("\n\n(Already read with AgentOutput(\"general-purpose#9\").)"),
            "{text}"
        );
        assert!(!text.contains("\n\nMapped the crate"), "{text}");
    }
}
