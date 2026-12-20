//! The notice a finished background subagent leaves in the transcript.
//!
//! The text the model receives is unchanged. Only its drawing changes:
//!
//! ```text
//!  ● explore#4  Audit the db layer · 1m27s · haiku-5-5 ▸      collapsed
//!
//!  ● explore#4  Audit the db layer · 1m27s · haiku-5-5 ▾      opened
//!     │ Summary                 the answer, as Markdown
//!     │ - Mapped the module and its three callers
//!     model haiku-5-5 · effort high
//! ```
//!
//! The head names the run's target (its description) with the elapsed
//! time and the short model as facts; the mark carries a finish, so no
//! word reads there. A failure keeps a dim `failed`, a cancel reads all
//! dim with `cancelled`, and the still-running count is gone (the task
//! panel owns live counts). Narrow rows shorten the target at a word;
//! the facts never drop. Opened, the notice shows the subagent's full
//! answer as Markdown (its summary line when the answer is not in the
//! text); the notice is collapsed by default. The head sits one column in,
//! under a tool row's mark, and the opened body at the tool body's column 4.
//!
//! A notice whose answer is the bare "Already read with AgentOutput" note
//! draws nothing: the AgentOutput row above it already holds the answer
//! (`already_read`, and the transcript adds no row for it).
//!
//! Text that does not parse is not a notice: `parse_background_notice`
//! returns `None` and the caller keeps the plain rendering.

use hoocode_code_tui_theme::theme;
use hoocode_tui_ratatui::Palette;
use hoocode_tui_render::{Component, Fold, FoldHost};
use hoocode_tui_util::{truncate_at_word, truncate_to_width, visible_width};
use once_cell::sync::Lazy;
use regex::Regex;

use crate::fold::{decorate_header, FoldState, ELLIPSIS, INDICATOR_CELLS};
use crate::tool_row;
use crate::tools::subagent::{elapsed_text, label_color, peek_gutter, strip_markdown, ReportRows};

/// The head's indent: one column, under a tool row's mark.
const HEAD_INDENT: &str = " ";

/// How a background subagent ended, as its notice words it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeVerdict {
    Finished,
    Failed,
    Cancelled,
}

/// A parsed background-subagent notice. Every field but `label` and
/// `verdict` is optional and missing when the text does not carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundNotice {
    /// The task's `type#n` label, e.g. `explore#4`.
    pub label: String,
    /// What the run was for, from `explore#4 ("…")`; empty when not given.
    pub description: String,
    /// The Agent call's tool call id, from the header. It finds the run (see
    /// `live::run_for_tool_call`), which a label alone cannot: labels are per
    /// session.
    pub call_id: Option<String>,
    pub verdict: NoticeVerdict,
    /// The task stopped early and can be resumed.
    pub partial: bool,
    /// The one-line summary of the answer; empty when there is none. A
    /// trailing `N still running.` machine trailer is stripped from it.
    pub summary: String,
    /// The subagent's full answer, as Markdown: the text after the machine
    /// block (the model and `resume_task_id` lines, then a blank row), kept
    /// verbatim. Empty when the text does not carry the answer (e.g.
    /// `(Already read with AgentOutput(…).)`).
    pub body: String,
    /// The model's short name, e.g. `haiku-5-5`.
    pub model: Option<String>,
    /// The reasoning effort, e.g. `high`.
    pub effort: Option<String>,
    /// The answer was already collected with AgentOutput: the text carries
    /// only the bare "Already read" note. Such a notice draws nothing.
    pub already_read: bool,
}

/// The header and the body after it. New headers are the loop's two-line
/// glance (`› ● explore#4  what it was for · done · haiku-5-5`, then the
/// machine line with the raw call id verbatim, the resume label and the
/// pointer); older session files carry the label-first paren-id form
/// (`Background agent explore#4 (id …) finished:`) or the original
/// tool-and-call-id form (`Background tool "Agent" (id …) finished:`),
/// which both still parse. Either way the call id and the body are
/// captured.
static HEADER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)^(?:Background tool "[^"]+" \(id ([^)]*)\) (?:finished|failed):|Background agent \S+ \(([^)]*)\) (?:finished|failed):|› [●⊗] [^\n]*\n  (\S+) · resume_task_id: \S+ · full result below)\n?(.*)$"#)
        .expect("background header")
});

/// `explore#4 ("what it was for") finished ● (partial …) — summary`, with the
/// description and the summary optional. The marks are the shared glyph set's
/// (`●` `⊗`); sessions saved before 2026-12-13 carry `✓` `✗` `⊘`, which still
/// parse.
static FIRST_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"^(\S+#\S+)(?: \("([^"]*)"\))? (finished [●✓]|failed [⊗✗]|cancelled [⊗⊘])( \(partial[^)]*\))?(?: — (.*))?$"#)
        .expect("background first line")
});

/// ` 4 still running.` at the end of the summary: a machine trailer,
/// dropped like the model marker (the head never renders it — the task
/// panel owns live counts — so it is stripped, never stored).
static STILL_TAIL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\s\d+ still running\.$").expect("still running tail"));

/// `[model: anthropic/claude-haiku-5-5, effort high]`, anywhere in the text.
static MODEL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[model: ([^,\]]+)(?:, effort ([^\]]+))?\]").expect("model marker"));

/// The model's short name: no provider, no `claude-` prefix.
fn short_model(id: &str) -> String {
    let name = id.trim().rsplit('/').next().unwrap_or(id.trim());
    name.strip_prefix("claude-").unwrap_or(name).to_string()
}

/// Read a background-subagent notice out of a message's text.
///
/// `None` for anything else, including a notice whose first line does not
/// carry a `type#n` label. The machine block (the model marker and the
/// `resume_task_id` line) is dropped here; the model marker moves to the
/// peek's own line.
pub fn parse_background_notice(text: &str) -> Option<BackgroundNotice> {
    let header = HEADER_RE.captures(text)?;
    // The new machine line's id travels verbatim: the elapsed lookup keys
    // on that exact string, so it is never altered, split or trimmed. The
    // older headers keep their trimmed key, as today.
    let call_id = match header.get(3) {
        Some(id) => Some(id.as_str().to_string()),
        None => header
            .get(1)
            .or_else(|| header.get(2))
            .map(|m| m.as_str().trim().to_string())
            .filter(|id| !id.is_empty()),
    };
    // Group 4 is the body after the new two-line header; group 3 is the
    // body after either older one-line header.
    let raw = header.get(4).or_else(|| header.get(3))?.as_str();
    // The first line is the summary's line. After it come the machine block
    // (the model and resume lines), then a blank row and the answer. A failed
    // notice has no blank row, so its whole rest is machine text.
    let first = MODEL_RE.replace_all(raw.split('\n').next()?, "");
    let first = first.trim();
    let rest = raw.split_once('\n').map_or("", |(_, rest)| rest);
    let (machine, answer) = rest.split_once("\n\n").unwrap_or((rest, ""));

    let (model, effort) = match MODEL_RE.captures(machine) {
        Some(caps) => (
            caps.get(1).map(|m| short_model(m.as_str())),
            caps.get(2).map(|m| m.as_str().trim().to_string()),
        ),
        None => (None, None),
    };

    let caps = FIRST_LINE_RE.captures(first)?;
    let verdict = match caps[3].split(' ').next() {
        Some("finished") => NoticeVerdict::Finished,
        Some("failed") => NoticeVerdict::Failed,
        _ => NoticeVerdict::Cancelled,
    };
    let summary = caps.get(5).map_or("", |m| m.as_str()).trim();
    let summary = STILL_TAIL_RE.replace(summary, "");
    let summary = summary.trim();
    let summary = summary.strip_suffix('.').unwrap_or(summary).trim();
    // The answer is verbatim, so a `resume_task_id` or `[model: …]` line
    // inside it survives. Only the bare "Already read" note is no answer.
    let answer = answer.trim();
    let already_read =
        answer.starts_with("(Already read with AgentOutput(") && !answer.contains('\n');
    let body = if already_read {
        String::new()
    } else {
        answer.to_string()
    };

    Some(BackgroundNotice {
        label: caps[1].to_string(),
        description: caps.get(2).map_or("", |m| m.as_str()).to_string(),
        call_id,
        verdict,
        partial: caps.get(4).is_some(),
        summary: summary.to_string(),
        body,
        model,
        effort,
        already_read,
    })
}

/// The notice as the transcript draws it: one head line, plus the answer as
/// Markdown (the summary when there is none) and the model when its toggle is
/// open.
pub struct BackgroundNoticeComponent {
    notice: BackgroundNotice,
    elapsed: Option<String>,
    expanded: bool,
    fold: FoldState,
    /// The answer's Markdown renderer. It parses on the first open draw, so a
    /// collapsed notice never builds it.
    report: ReportRows,
}

impl BackgroundNoticeComponent {
    /// The elapsed time comes from the subagent inbox, when it still knows
    /// the task.
    pub fn new(notice: BackgroundNotice) -> Self {
        let elapsed = notice
            .call_id
            .as_deref()
            .and_then(|call_id| elapsed_text(call_id, &notice.label));
        Self::with_elapsed(notice, elapsed)
    }

    pub fn with_elapsed(notice: BackgroundNotice, elapsed: Option<String>) -> Self {
        Self {
            notice,
            elapsed,
            expanded: false,
            fold: FoldState::new("background"),
            report: ReportRows::default(),
        }
    }

    /// Whether opening shows anything: an answer, a summary or a model line.
    fn can_open(&self) -> bool {
        !self.notice.body.is_empty()
            || !strip_markdown(&self.notice.summary).is_empty()
            || self.notice.model.is_some()
    }

    /// The block's own toggle; collapsed is the one-line head, expanded
    /// the whole answer.
    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }

    /// Whether the block's own toggle is open.
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    fn head_line(&self, width: usize) -> String {
        let t = theme();
        let notice = &self.notice;
        // The mark carries the verdict, as the tool-row done mark does: a
        // green `●` for a finish (no word), a red `⊗` with a dim `failed`
        // word, a dim `⊗` for a cancel with the whole row dim. `(partial)`
        // is dim too: yellow is blocking only. The still-running count is
        // gone: the task panel owns live counts.
        let cancelled = notice.verdict == NoticeVerdict::Cancelled;
        let (mark, mark_tone, word) = match notice.verdict {
            NoticeVerdict::Finished => ("●", "success", None),
            NoticeVerdict::Failed => ("⊗", "error", Some("failed")),
            NoticeVerdict::Cancelled => ("⊗", "dim", Some("cancelled")),
        };
        // A cancel dims the whole row; otherwise only the mark may be red.
        let ink = |tone: &'static str| if cancelled { "dim" } else { tone };
        let fact_tone = ink("muted");
        let mut line = format!(
            "{} {}",
            t.fg(mark_tone, mark),
            t.fg(ink(label_color(&notice.label, "accent")), &notice.label),
        );
        // The facts after the target never drop; the target shortens at a
        // word when the row runs out of room.
        let mut facts: Vec<String> = Vec::new();
        if let Some(word) = word {
            facts.push(word.to_string());
        }
        if let Some(elapsed) = &self.elapsed {
            facts.push(elapsed.clone());
        }
        if let Some(model) = &notice.model {
            facts.push(model.clone());
        }
        let separator = visible_width(" · ");
        let facts_width: usize = facts
            .iter()
            .map(|fact| separator + visible_width(fact))
            .sum();
        let partial_width = if notice.partial {
            " (partial)".len()
        } else {
            0
        };
        let gap_width = if notice.description.is_empty() && !notice.partial {
            0
        } else if notice.description.is_empty() {
            1
        } else {
            2
        };
        let budget = width.saturating_sub(
            2 + visible_width(&notice.label) + gap_width + partial_width + facts_width,
        );
        let target = truncate_at_word(&notice.description, budget);
        if target.is_empty() {
            if notice.partial {
                line.push(' ');
            }
        } else {
            line.push_str("  ");
            line.push_str(&t.fg(ink("text"), &target));
        }
        if notice.partial {
            line.push_str(&t.fg("dim", " (partial)"));
        }
        for (index, fact) in facts.iter().enumerate() {
            line.push_str(&t.fg("dim", " · "));
            let tone = if index == 0 && word.is_some() {
                "dim"
            } else {
                fact_tone
            };
            line.push_str(&t.fg(tone, fact));
        }
        line
    }
}

impl Component for BackgroundNoticeComponent {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn render(&mut self, width: u16) -> Vec<String> {
        let width = width as usize;
        let t = theme();
        // The head is indented one column; a head that can open leaves its
        // indicator two cells.
        let can_open = self.can_open();
        let head_room = width.saturating_sub(
            visible_width(HEAD_INDENT) + if can_open { INDICATOR_CELLS } else { 0 },
        );
        let mut lines = vec![format!("{HEAD_INDENT}{}", self.head_line(head_room))];
        if self.expanded {
            let gutter = peek_gutter();
            let inner = width.saturating_sub(visible_width(&gutter)).max(1);
            if !self.notice.body.is_empty() {
                for row in self.report.render(&self.notice.body, inner) {
                    lines.push(format!("{gutter}{row}"));
                }
            } else {
                let summary = strip_markdown(&self.notice.summary);
                if !summary.is_empty() {
                    let shown = truncate_to_width(&summary, inner, ELLIPSIS, false);
                    lines.push(format!("{gutter}{}", t.fg("toolOutput", &shown)));
                }
            }
            if let Some(model) = &self.notice.model {
                let mut line = format!("model {model}");
                if let Some(effort) = &self.notice.effort {
                    line.push_str(&format!(" · effort {effort}"));
                }
                let indent = " ".repeat(tool_row::BODY_INDENT);
                lines.push(format!("{indent}{}", t.fg("dim", &line)));
            }
        }
        let mut lines: Vec<String> = lines
            .into_iter()
            .map(|line| truncate_to_width(&line, width, ELLIPSIS, false))
            .collect();
        decorate_header(
            &mut lines,
            &[0],
            can_open,
            self.expanded,
            self.fold.focused(),
            width,
            &Palette::current(),
        );
        lines
    }

    fn fold_host(&self) -> Option<&dyn FoldHost> {
        Some(self)
    }

    fn fold_host_mut(&mut self) -> Option<&mut dyn FoldHost> {
        Some(self)
    }
}

impl FoldHost for BackgroundNoticeComponent {
    fn folds(&self) -> Vec<Fold> {
        vec![Fold {
            id: self.fold.id().to_string(),
            label: "Background run".to_string(),
            header: vec![0],
            fold_line: None,
            expanded: self.expanded,
            can_open: self.can_open(),
        }]
    }

    fn set_fold_expanded(&mut self, id: &str, expanded: bool) -> bool {
        if !self.fold.is(id) {
            return false;
        }
        self.set_expanded(expanded);
        true
    }

    fn set_fold_focus(&mut self, id: Option<&str>) {
        self.fold.set_focus(id);
    }

    fn fold_text(&self, id: &str) -> Option<String> {
        self.fold.is(id).then(|| {
            let mut text = format!("{} {}", self.notice.label, self.notice.description);
            let answer = if self.notice.body.is_empty() {
                &self.notice.summary
            } else {
                &self.notice.body
            };
            if !answer.is_empty() {
                text.push_str(&format!("\n{answer}"));
            }
            text
        })
    }
}
