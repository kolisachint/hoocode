//! `core/tools/subagent.ts` renderers: the `Agent` call line and `AgentOutput`
//! (its call, and the result body or roster). The legacy `Task`/`AgentOutput`
//! names render through the same functions.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use hoocode_ai_types::Content;
use hoocode_code_agent_session::format::format_duration_secs;
use hoocode_code_subagents::inbox::subagent_inbox;
use hoocode_code_subagents::live::{self as live, run_for_tool_call};
use hoocode_code_tui_theme::{agent_color_for, get_markdown_theme, theme};
use hoocode_tui_components::markdown::js_trim;
use hoocode_tui_components::{DefaultTextStyle, Markdown, Text};
use hoocode_tui_render::{Component, ComponentHandle};
use hoocode_tui_util::{truncate_to_width, wrap_text_with_ansi};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use super::text;
use crate::fold::{more_lines_hint, peek_block, ELLIPSIS};
use crate::tool_execution::{
    ToolRenderContext, ToolRenderDefinition, ToolRenderResultOptions, ToolResultView,
};
use crate::tool_row;
use crate::tool_signal::ToolResult;

/// A subagent call's word on its task, as a group line counts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutcome {
    pub state: TaskState,
    /// The task an `AgentOutput` call asked about. Polls of one task count
    /// once, with its latest state. `None` counts the call on its own.
    pub task: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Done,
    Failed,
    Stopped,
    Running,
}

/// A JS value as `String(value ?? "")` prints it.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => super::search::js_number(other),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(_) => true,
    }
}

/// The color of a `type#n` label's agent, or `fallback` for a raw id.
pub(crate) fn label_color(label: &str, fallback: &'static str) -> &'static str {
    match label.find('#') {
        Some(i) if i > 0 => agent_color_for(hoocode_tui_util::text_slice::prefix(label, i)),
        _ => fallback,
    }
}

pub fn format_task_call(args: &Value) -> String {
    format_task_call_at(args, false)
}

/// [`format_task_call`], and at the full stop the rest of the task text under
/// the header line (the header names the task by its first line only).
pub fn format_task_call_at(args: &Value, expanded: bool) -> String {
    let t = theme();
    let agent_type = match args.get("subagent_type") {
        None | Some(Value::Null) => "agent".to_string(),
        Some(v) => js_string(Some(v)),
    };
    // The line says the tool's own name: `Agent explore`, `Agent resume
    // explore`. The pin's `Agent [explore]` was right about the word while the
    // tool was still called `Task`; now the two agree.
    let title = if truthy(args.get("resume_task_id")) {
        "Agent resume"
    } else {
        "Agent"
    };
    let mut tail = String::new();
    if let Some(summary) = task_summary(args) {
        tail.push_str(&t.fg("text", &format!(" · {summary}")));
    }
    if args.get("background").and_then(Value::as_bool) == Some(true) {
        tail.push_str(&t.fg("dim", " · background"));
    }
    let mut line = format!(
        "{} {}{tail}",
        t.fg("toolTitle", &t.bold(title)),
        t.fg("text", &agent_type),
    );
    if expanded {
        if let Some(rest) = task_rest(args) {
            line.push('\n');
            line.push_str(&t.fg("dim", &rest));
        }
    }
    line
}

/// The lines of the task text after the first: what the header leaves out.
fn task_rest(args: &Value) -> Option<String> {
    let text = ["description", "prompt"]
        .iter()
        .filter_map(|key| args.get(*key).and_then(Value::as_str))
        .find(|s| !js_trim(s.lines().next().unwrap_or("")).is_empty())?;
    let rest: Vec<&str> = text.lines().skip(1).collect();
    let rest = rest.join("\n");
    let rest = js_trim(&rest);
    (!rest.is_empty()).then(|| rest.to_string())
}

/// What the Agent call line says the task is: `description` when given, else
/// the first line of `prompt`. The first line only, so the call stays one row.
fn task_summary(args: &Value) -> Option<String> {
    ["description", "prompt"]
        .iter()
        .filter_map(|key| args.get(*key).and_then(Value::as_str))
        .find_map(|s| {
            let line = js_trim(s.lines().next().unwrap_or(""));
            (!line.is_empty()).then(|| line.to_string())
        })
}

pub fn format_task_output_call(args: &Value) -> String {
    let t = theme();
    let target = if truthy(args.get("list")) {
        "list".to_string()
    } else {
        js_string(args.get("task_id"))
    };
    let styled = match target.find('#') {
        Some(i) if i > 0 => t.fg(
            agent_color_for(hoocode_tui_util::text_slice::prefix(&target, i)),
            &target,
        ),
        _ => t.fg("dim", &target),
    };
    format!(
        "{} {styled}{}",
        t.fg("toolTitle", &t.bold("AgentOutput")),
        if truthy(args.get("wait")) {
            t.fg("dim", " (wait)")
        } else {
            String::new()
        }
    )
}

/// One roster line, its label, description (dim), status and rest coloured.
/// Other lines pass through.
fn roster_line(line: &str) -> String {
    let t = theme();
    match ROSTER_LINE.captures(line) {
        None => t.fg("toolOutput", line),
        Some(caps) => {
            let label = &caps[1];
            let description = caps.get(2).map_or("", |m| m.as_str());
            let status = &caps[3];
            let rest = &caps[4];
            let status_color = if status == "running" {
                "accent"
            } else if status.starts_with("done") {
                "success"
            } else if status == "collected" || status == "cancelled" {
                "muted"
            } else {
                "error"
            };
            format!(
                "- {}{}  {}{}",
                t.fg(label_color(label, "accent"), label),
                t.fg("dim", description),
                t.fg(status_color, status),
                t.fg("dim", rest)
            )
        }
    }
}

static ROSTER_LINE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"^- (\S+)( \("[^"]*"\))?\s{2}(running|done \(uncollected\)|collected|failed|stalled|timeout|cancelled)(.*)$"#)
        .expect("roster line")
});

fn now_ms() -> u64 {
    hoocode_code_task_store::now_ms()
}

/// The text blocks of a result, joined by newlines.
fn result_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            Content::Text(tc) if !tc.text.is_empty() => Some(tc.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The status word of a single task's result (not the roster, not an empty list).
fn card_status(result: &ToolResultView<'_>) -> Option<String> {
    let has_task = result
        .details
        .get("task_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty());
    if !has_task {
        return None;
    }
    result
        .details
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| *s != "list" && *s != "empty")
        .map(String::from)
}

fn status_tone(status: &str) -> &'static str {
    match status {
        "done" => "success",
        "running" => "accent",
        "collected" => "muted",
        "cancelled" | "unknown" => "dim",
        _ => "error",
    }
}

/// How long a task has run, in the panel's format, once the inbox knows it.
/// The run is found by its id (the Agent call's run), not by label: labels
/// are per session, and another session's `explore#1` is another run. A call
/// id reused since (some providers number calls per turn) names another run,
/// so the label must match too.
pub(crate) fn elapsed_text(call_id: &str, label: &str) -> Option<String> {
    let run = hoocode_code_subagents::live::run_for_tool_call(call_id)?;
    subagent_inbox()
        .get(&run)
        .filter(|r| r.label == label)
        .and_then(|_| elapsed_for_run(&run))
}

/// How long the run with this id (its pool task id) has run.
pub(crate) fn elapsed_for_run(run_id: &str) -> Option<String> {
    let record = subagent_inbox()
        .get(run_id)
        .filter(|r| r.task_id == run_id)?;
    let ms = record
        .ended_at
        .unwrap_or_else(now_ms)
        .saturating_sub(record.started_at);
    (ms > 0).then(|| format_duration_secs(ms as f64 / 1000.0))
}

/// The roster of background subagents (`AgentOutput list`), one row per task,
/// trimmed to the peek budget. A single task's body is not built here: its
/// peek is `peek_body`.
pub fn format_task_output_result(result: &ToolResultView<'_>, expanded: bool) -> String {
    let text = result_text(result.content);
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    peek_block(expanded, &lines, |shown| {
        shown.iter().map(|line| roster_line(line)).collect()
    })
}

/// The rows a result shows at peek.
const SUMMARY_ROWS: usize = 3;
/// An Agent block's body rows carry no gutter: the block indents them (dim,
/// column 4), like every tool body.
const GUTTER_WIDTH: usize = 0;

/// The gutter a background notice draws before its rows: `    │ `, the
/// body's indent (`tool_row::BODY_INDENT`) then the bar.
pub(crate) fn peek_gutter() -> String {
    let indent = " ".repeat(tool_row::BODY_INDENT);
    format!("{indent}{} ", theme().fg("borderMuted", "│"))
}

/// One line of markdown as plain words: no emphasis, heading or bullet marks.
pub(crate) fn strip_markdown(line: &str) -> String {
    let line = line.trim().trim_start_matches('#').trim_start();
    let line = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .unwrap_or(line);
    line.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .trim()
        .to_string()
}

/// The peek rows of a body: the first `SUMMARY_ROWS` rows of its plain prose,
/// wrapped to `width` behind a gutter, then how many rows are left. The open
/// row renders the whole report as Markdown instead (see [`ReportRows`]).
fn summary_rows(body: &str, width: usize) -> Vec<String> {
    let t = theme();
    let gutter = String::new();
    let inner = width.saturating_sub(GUTTER_WIDTH).max(1);
    let rows: Vec<String> = body
        .split('\n')
        .map(strip_markdown)
        .filter(|line| !line.is_empty())
        .flat_map(|line| wrap_text_with_ansi(&line, inner))
        .collect();
    let mut out: Vec<String> = rows
        .iter()
        .take(SUMMARY_ROWS)
        .map(|row| format!("{gutter}{}", t.fg("toolOutput", row)))
        .collect();
    if rows.len() > SUMMARY_ROWS {
        out.push(format!(
            "{gutter}{}",
            more_lines_hint(rows.len() - SUMMARY_ROWS)
        ));
    }
    out
}

/// Most rows the open row draws of a report. A subagent's report can run to
/// thousands of lines; past this the rest is a pointer, so one open block
/// cannot flood the transcript (or its per-frame layout).
pub(crate) const REPORT_MAX_ROWS: usize = 400;

/// A report in the open row: rendered as Markdown (headings, lists, code
/// blocks and tables keep their shape), in the tool body's ink, capped at
/// [`REPORT_MAX_ROWS`].
///
/// The `Markdown` is built once, on first render, and keeps its own lines per
/// width, so a frame that redraws an unchanged block costs a cache lookup,
/// not a parse. The peek (closed) row never builds it.
#[derive(Default)]
pub(crate) struct ReportRows {
    md: Option<Markdown>,
    /// The body last handed to the parser, so an unchanged body is neither
    /// copied nor compared inside the parser on every frame.
    source: String,
    /// Source lines left out of the parse (past [`REPORT_MAX_ROWS`]).
    rest_lines: usize,
}

/// The key a block keeps its [`ReportRows`] under in its renderer objects.
const REPORT_KEY: &str = "subagent.report";

/// This block's report renderer, kept across rebuilds: a toggle or a live
/// update rebuilds the block's components, and the parsed report survives.
fn report_rows(objects: &mut HashMap<String, Rc<dyn Any>>) -> Rc<RefCell<ReportRows>> {
    if let Some(rows) = objects
        .get(REPORT_KEY)
        .and_then(|o| o.clone().downcast::<RefCell<ReportRows>>().ok())
    {
        return rows;
    }
    let rows = Rc::new(RefCell::new(ReportRows::default()));
    objects.insert(REPORT_KEY.into(), rows.clone());
    rows
}

impl ReportRows {
    pub(crate) fn render(&mut self, body: &str, width: usize) -> Vec<String> {
        let md = self.md.get_or_insert_with(|| {
            Markdown::new(
                "",
                0,
                0,
                get_markdown_theme(),
                Some(DefaultTextStyle {
                    color: Some(Box::new(|s: &str| theme().fg("toolOutput", s))),
                    ..Default::default()
                }),
            )
        });
        if self.source != body {
            // Parse only the lines that can show: each source line draws at
            // least one row, so the first REPORT_MAX_ROWS lines are enough.
            // A 32k-character report parsed whole took 125 ms cold.
            let head_end = body
                .match_indices('\n')
                .nth(REPORT_MAX_ROWS - 1)
                .map_or(body.len(), |(i, _)| i);
            // `head_end` is a line break's byte, so both halves are whole.
            let (head, rest) = (
                body.get(..head_end).unwrap_or(body),
                body.get(head_end..).unwrap_or(""),
            );
            self.rest_lines = rest.lines().filter(|l| !l.is_empty()).count();
            md.set_text(head);
            self.source = body.to_string();
        }
        let rendered = md.render_shared(width.max(1) as u16);
        // Markdown pads blocks with blank rows; the block draws its own gap.
        let start = rendered
            .iter()
            .position(|row| !row.trim().is_empty())
            .unwrap_or(rendered.len());
        let end = rendered
            .iter()
            .rposition(|row| !row.trim().is_empty())
            .map_or(start, |i| i + 1);
        let rows = &rendered[start..end];
        let mut out: Vec<String> = rows.iter().take(REPORT_MAX_ROWS).cloned().collect();
        let hidden = rows.len().saturating_sub(REPORT_MAX_ROWS) + self.rest_lines;
        if hidden > 0 {
            out.push(more_lines_hint(hidden));
        }
        out
    }
}

/// A result body: three rows of plain prose at peek, the Markdown report
/// when open.
struct PeekBody {
    text: String,
    expanded: bool,
    report: Rc<RefCell<ReportRows>>,
}

impl Component for PeekBody {
    fn render(&mut self, width: u16) -> Vec<String> {
        if self.expanded {
            self.report.borrow_mut().render(&self.text, width as usize)
        } else {
            summary_rows(&self.text, width as usize)
        }
    }
}

/// A result's body: the three-row summary at peek, the report when open.
fn peek_body(text: String, expanded: bool, report: Rc<RefCell<ReportRows>>) -> ComponentHandle {
    Rc::new(RefCell::new(PeekBody {
        text,
        expanded,
        report,
    }))
}

/// The renderer state key a block sets while its subagent run is live (the
/// block is then not frozen; see `ToolExecutionComponent::is_freezable`).
pub(crate) const LIVE_KEY: &str = "subagent.live";

/// The rows an Agent block shows while its run is going: the last few rows of
/// the run's activity, behind the peek gutter. Once the run settles, the
/// block's own result (`fallback`) takes over.
struct LiveTail {
    run: Option<String>,
    fallback: String,
    /// The call is still streaming its partial result (the run is starting).
    partial: bool,
    /// The full stop: nothing is cut, long rows wrap.
    expanded: bool,
    /// The settled report, as the open row draws it.
    report: Rc<RefCell<ReportRows>>,
    /// What ran it, which the closed row leaves out: `explore#4 · haiku-5-5`.
    ran_as: Option<String>,
}

impl LiveTail {
    fn is_live(&self) -> bool {
        self.partial || self.run.as_deref().is_some_and(live::is_running)
    }
}

impl Component for LiveTail {
    fn render(&mut self, width: u16) -> Vec<String> {
        if !self.is_live() {
            return if self.expanded {
                let ran_as = self.ran_as.as_ref().map(|ran_as| {
                    let room = (width as usize).max(1);
                    theme().fg("dim", &truncate_to_width(ran_as, room, ELLIPSIS, false))
                });
                let report = self
                    .report
                    .borrow_mut()
                    .render(&self.fallback, width as usize);
                ran_as.into_iter().chain(report).collect()
            } else {
                summary_rows(&self.fallback, width as usize)
            };
        }
        let t = theme();
        let gutter = String::new();
        let rows = self.run.as_deref().map(live::tail).unwrap_or_default();
        if rows.is_empty() {
            return vec![format!("{gutter}{}", t.fg("muted", "starting…"))];
        }
        let inner = (width as usize).saturating_sub(GUTTER_WIDTH).max(1);
        rows.iter()
            .flat_map(|row| {
                let cut: Vec<String> = if self.expanded {
                    wrap_text_with_ansi(row, inner)
                } else {
                    vec![truncate_to_width(row, inner, ELLIPSIS, false)]
                };
                cut.into_iter()
                    .map(|row| format!("{gutter}{}", t.fg("toolOutput", &row)))
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

/// The result slot of an Agent call: the live tail for its run, or the result
/// text once settled. The run is the one the partial named, or else the one
/// this call dispatched (a background call's placeholder names none).
fn agent_result(
    result: &ToolResultView<'_>,
    options: ToolRenderResultOptions,
    ctx: &mut ToolRenderContext<'_>,
) -> ComponentHandle {
    let run = result
        .details
        .get("poolTaskId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| run_for_tool_call(ctx.tool_call_id));
    let view = LiveTail {
        run,
        fallback: result_text(result.content),
        partial: options.is_partial,
        expanded: options.expanded,
        report: report_rows(ctx.objects),
        ran_as: result
            .details
            .get("ranAs")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    if view.is_live() {
        ctx.state.insert(LIVE_KEY.into(), Value::Bool(true));
    } else {
        ctx.state.remove(LIVE_KEY);
    }
    Rc::new(RefCell::new(view))
}

pub fn task_definition() -> ToolRenderDefinition {
    ToolRenderDefinition {
        render_call: Some(Rc::new(|args, ctx| {
            Ok(text(format_task_call_at(args, ctx.expanded)))
        })),
        render_result: Some(Rc::new(|result, options, ctx| {
            Ok(agent_result(result, options, ctx))
        })),
    }
}

/// What a subagent call said about its task, once its result is in. `None`
/// while the call is a background placeholder (its word comes from the
/// `AgentOutput` that collects it) and for a roster, which names no task.
pub fn task_outcome(tool: &str, args: &Value, result: Option<&ToolResult>) -> Option<TaskOutcome> {
    match tool {
        "Agent" => {
            let background = truthy(args.get("background"))
                || result.is_some_and(|r| truthy(r.details.get("background")));
            if background {
                return None;
            }
            let state = result.map_or(TaskState::Running, settled_state);
            Some(TaskOutcome { state, task: None })
        }
        "AgentOutput" => {
            if truthy(args.get("list")) {
                return None;
            }
            let task = js_string(args.get("task_id"));
            let task = task.trim();
            if task.is_empty() {
                return None;
            }
            let state = match result {
                None => TaskState::Running,
                Some(r)
                    if matches!(
                        r.details.get("status").and_then(Value::as_str),
                        Some("list" | "empty")
                    ) =>
                {
                    return None
                }
                Some(r) => settled_state(r),
            };
            Some(TaskOutcome {
                state,
                task: Some(task.to_string()),
            })
        }
        _ => None,
    }
}

/// A finished call's word on its task, from its error text or its details.
fn settled_state(result: &ToolResult) -> TaskState {
    if result.is_error {
        return if result_text(&result.content).contains("cancelled by user") {
            TaskState::Stopped
        } else {
            TaskState::Failed
        };
    }
    match result.details.get("status").and_then(Value::as_str) {
        Some("done" | "collected") => TaskState::Done,
        Some("running") => TaskState::Running,
        Some("cancelled") => TaskState::Stopped,
        Some(_) => TaskState::Failed,
        None => match result.details.get("ok").and_then(Value::as_bool) {
            Some(false) => TaskState::Failed,
            _ => TaskState::Done,
        },
    }
}

/// What an `AgentOutput` call's header learns from its result.
#[derive(Default)]
struct OutputCallState {
    /// The task's status word: `done`, `running`, `failed`, ...
    status: Option<String>,
    /// How long the task has run, e.g. `6m05s`.
    elapsed: Option<String>,
}

const OUTPUT_CALL_KEY: &str = "subagent.outputCall";

fn output_call_state(objects: &mut HashMap<String, Rc<dyn Any>>) -> Rc<RefCell<OutputCallState>> {
    if let Some(existing) = objects.get(OUTPUT_CALL_KEY) {
        if let Ok(state) = existing.clone().downcast::<RefCell<OutputCallState>>() {
            return state;
        }
    }
    let state = Rc::new(RefCell::new(OutputCallState::default()));
    objects.insert(OUTPUT_CALL_KEY.into(), state.clone());
    state
}

/// The `AgentOutput` call line, read at render time so the status a result
/// settles reaches the header without re-running the call slot. It reads as
/// `AgentOutput <handle> · <status> · <elapsed>`.
struct OutputCall {
    args: Value,
    state: Rc<RefCell<OutputCallState>>,
}

impl Component for OutputCall {
    fn render(&mut self, width: u16) -> Vec<String> {
        let t = theme();
        let mut line = format_task_output_call(&self.args);
        let state = self.state.borrow();
        if let Some(status) = &state.status {
            line.push_str(&t.fg("dim", " · "));
            line.push_str(&t.fg(status_tone(status), status));
            if let Some(elapsed) = &state.elapsed {
                line.push_str(&t.fg("dim", &format!(" · {elapsed}")));
            }
        }
        Text::new(line, 0, 0).render(width)
    }
}

pub fn task_output_definition() -> ToolRenderDefinition {
    ToolRenderDefinition {
        render_call: Some(Rc::new(|args, ctx| {
            let state = output_call_state(ctx.objects);
            Ok(Rc::new(RefCell::new(OutputCall {
                args: args.clone(),
                state,
            })))
        })),
        render_result: Some(Rc::new(|result, options, ctx| {
            let Some(status) = card_status(result) else {
                // The roster keeps the peek budget of five lines.
                return Ok(text(format_task_output_result(result, options.expanded)));
            };
            let state = output_call_state(ctx.objects);
            {
                let mut s = state.borrow_mut();
                s.status = Some(status);
                // By the run's id, which AgentOutput reports as `runId`: the
                // handle the model passed is a label, and labels are per session.
                s.elapsed = result
                    .details
                    .get("runId")
                    .and_then(Value::as_str)
                    .and_then(elapsed_for_run);
            }
            Ok(peek_body(
                result_text(result.content),
                options.expanded,
                report_rows(ctx.objects),
            ))
        })),
    }
}
