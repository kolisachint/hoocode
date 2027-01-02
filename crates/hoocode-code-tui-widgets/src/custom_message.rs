//! `components/custom-message.ts`, `components/branch-summary-message.ts`
//! and `components/compaction-summary-message.ts`: the message kinds drawn on
//! the custom-message fill.

use std::cell::RefCell;
use std::rc::Rc;

use crate::fold::{decorate_header, first_shown_row, FoldState};
use hoocode_agent_types::{BranchSummaryMessage, CompactionSummaryMessage, CustomMessage};
use hoocode_ai_types::{Content, UserContent};
use hoocode_code_agent_session::format::format_tokens;
use hoocode_code_tui_keybindings::key_text;
use hoocode_code_tui_theme::{apply_block_fill, message_label, theme, BlockFill};
use hoocode_tui_components::{
    BoxComponent, DefaultTextStyle, Markdown, MarkdownTheme, Spacer, Text,
};
use hoocode_tui_ratatui::core::text::Span;
use hoocode_tui_ratatui::Palette;
use hoocode_tui_render::{Component, Container, Fold, FoldHost};
use hoocode_tui_util::{truncate_to_width, visible_width};

fn custom_text_markdown(text: &str, markdown_theme: MarkdownTheme) -> Markdown {
    Markdown::new(
        text,
        0,
        0,
        markdown_theme,
        Some(DefaultTextStyle {
            color: Some(Box::new(|s: &str| theme().fg("customMessageText", s))),
            ..Default::default()
        }),
    )
}

/// The hint a folded message ends with: Ctrl+O opens it at peek.
fn peek_hint() -> String {
    theme().fg("dim", &peek_hint_text())
}

/// The folded hint as plain text, for rows drawn with ratatui.
fn peek_hint_text() -> String {
    format!(" · {} for peek", key_text("app.tools.expand"))
}

/// The folded (outline) line: label, plain summary and peek hint on one row.
/// The summary gives way first: it is cut to the room the label and hint
/// leave. If that room is under 10 columns the hint is dropped. The row is
/// never wrapped onto a second row.
struct OneRow {
    label: String,
    summary: String,
    hint: String,
    /// Cells kept free at the end for the open or closed indicator.
    reserve: usize,
}

impl Component for OneRow {
    fn render(&mut self, width: u16) -> Vec<String> {
        let width = (width as usize).saturating_sub(self.reserve).max(1);
        let label_width = visible_width(&self.label);
        let mut hint = self.hint.as_str();
        let mut room = width.saturating_sub(label_width + 1 + visible_width(hint));
        if room < 10 {
            hint = "";
            room = width.saturating_sub(label_width + 1);
        }
        let summary = truncate_to_width(&self.summary, room, "…", false);
        let line = format!(
            "{} {}{}",
            self.label,
            theme().fg("customMessageText", &summary),
            hint
        );
        vec![truncate_to_width(&line, width, "…", false)]
    }

    fn invalidate(&mut self) {}
}

/// Draws a summary block's rows with the header decorations and records
/// the header row for the fold host.
fn decorated(
    mut rows: Vec<String>,
    width: u16,
    expanded: bool,
    focused: bool,
    last_header: &mut Vec<usize>,
) -> Vec<String> {
    *last_header = first_shown_row(&rows).into_iter().collect();
    decorate_header(
        &mut rows,
        last_header,
        true,
        expanded,
        focused,
        usize::from(width),
        &Palette::current(),
    );
    rows
}

/// The fold host of a block of this file: one block, its header the first
/// row that shows something.
macro_rules! summary_fold_host {
    ($ty:ty, $label:expr, $text:expr) => {
        impl FoldHost for $ty {
            fn folds(&self) -> Vec<Fold> {
                vec![Fold {
                    id: self.fold.id().to_string(),
                    label: $label.to_string(),
                    header: self.last_header.clone(),
                    fold_line: None,
                    expanded: self.expanded,
                    can_open: true,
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
                #[allow(clippy::redundant_closure_call)]
                self.fold.is(id).then(|| ($text)(self))
            }
        }
    };
}

/// `CustomMessageComponent`: a displayed custom message, as its label over
/// its markdown. Outline folds it to its label and first line; peek (the
/// default) shows all of it. (Extension message renderers arrive with 12.3.)
pub struct CustomMessageComponent {
    message: CustomMessage,
    markdown_theme: Rc<dyn Fn() -> MarkdownTheme>,
    expanded: bool,
    container: Container,
    fold: FoldState,
    last_header: Vec<usize>,
}

impl CustomMessageComponent {
    pub fn new(message: CustomMessage, markdown_theme: Rc<dyn Fn() -> MarkdownTheme>) -> Self {
        let mut this = Self {
            message,
            markdown_theme,
            expanded: true,
            container: Container::new(),
            fold: FoldState::new("message"),
            last_header: Vec::new(),
        };
        this.rebuild();
        this
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
        self.rebuild();
    }

    /// Whether the block's own toggle (UI-21 P4) is open.
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// The message's text, as the markdown shows it.
    fn message_text(&self) -> String {
        match &self.message.content {
            UserContent::Text(text) => text.clone(),
            UserContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|c| match c {
                    Content::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    fn rebuild(&mut self) {
        let mut sheet = BoxComponent::new(1, 1, None);
        apply_block_fill(&mut sheet, BlockFill::CustomMessageBg);
        let text = self.message_text();
        if self.expanded {
            sheet.add_child(Rc::new(RefCell::new(Text::new(
                message_label(&self.message.custom_type),
                0,
                0,
            ))));
            sheet.add_child(Rc::new(RefCell::new(Spacer::new(1))));
            sheet.add_child(Rc::new(RefCell::new(custom_text_markdown(
                &text,
                (self.markdown_theme)(),
            ))));
        } else {
            let first = text.lines().map(str::trim).find(|l| !l.is_empty());
            sheet.add_child(Rc::new(RefCell::new(OneRow {
                label: message_label(&self.message.custom_type),
                summary: first.unwrap_or("").to_string(),
                hint: peek_hint(),
                reserve: crate::fold::INDICATOR_CELLS,
            })));
        }
        self.container.clear();
        self.container
            .add_child(Rc::new(RefCell::new(Spacer::new(1))));
        self.container.add_child(Rc::new(RefCell::new(sheet)));
    }
}

impl Component for CustomMessageComponent {
    fn render(&mut self, width: u16) -> Vec<String> {
        let rows = self.container.render(width);
        decorated(
            rows,
            width,
            self.expanded,
            self.fold.focused(),
            &mut self.last_header,
        )
    }

    fn fold_host(&self) -> Option<&dyn FoldHost> {
        Some(self)
    }

    fn fold_host_mut(&mut self) -> Option<&mut dyn FoldHost> {
        Some(self)
    }

    fn invalidate(&mut self) {
        self.rebuild();
    }
}

summary_fold_host!(CustomMessageComponent, "Message", |this: &Self| this
    .message_text());

/// A summary message's sheet: its label, then either the folded line (the
/// caller's text in the folded style, with the peek hint) or the markdown body.
fn summary_sheet(
    label: String,
    folded: &str,
    body: &str,
    expanded: bool,
    markdown_theme: &Rc<dyn Fn() -> MarkdownTheme>,
) -> BoxComponent {
    let mut sheet = BoxComponent::new(1, 1, None);
    apply_block_fill(&mut sheet, BlockFill::CustomMessageBg);
    sheet.add_child(Rc::new(RefCell::new(Text::new(label, 0, 0))));
    sheet.add_child(Rc::new(RefCell::new(Spacer::new(1))));
    if expanded {
        sheet.add_child(Rc::new(RefCell::new(custom_text_markdown(
            body,
            (markdown_theme)(),
        ))));
    } else {
        sheet.add_child(Rc::new(RefCell::new(Text::new(
            format!("{}{}", theme().fg("customMessageText", folded), peek_hint()),
            0,
            0,
        ))));
    }
    sheet
}

/// `BranchSummaryMessageComponent`: the summary of an abandoned branch,
/// folded to one line until expanded.
pub struct BranchSummaryMessageComponent {
    message: BranchSummaryMessage,
    markdown_theme: Rc<dyn Fn() -> MarkdownTheme>,
    expanded: bool,
    sheet: BoxComponent,
    fold: FoldState,
    last_header: Vec<usize>,
}

impl BranchSummaryMessageComponent {
    pub fn new(
        message: BranchSummaryMessage,
        markdown_theme: Rc<dyn Fn() -> MarkdownTheme>,
    ) -> Self {
        let mut this = Self {
            message,
            markdown_theme,
            expanded: false,
            sheet: BoxComponent::new(1, 1, None),
            fold: FoldState::new("branch"),
            last_header: Vec::new(),
        };
        this.update_display();
        this
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
        self.update_display();
    }

    /// Whether the block's own toggle (UI-21 P4) is open.
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    fn update_display(&mut self) {
        let body = format!("**Branch Summary**\n\n{}", self.message.summary);
        self.sheet = summary_sheet(
            message_label("branch"),
            "Branch summary",
            &body,
            self.expanded,
            &self.markdown_theme,
        );
    }
}

impl Component for BranchSummaryMessageComponent {
    fn render(&mut self, width: u16) -> Vec<String> {
        let rows = self.sheet.render(width);
        decorated(
            rows,
            width,
            self.expanded,
            self.fold.focused(),
            &mut self.last_header,
        )
    }

    fn fold_host(&self) -> Option<&dyn FoldHost> {
        Some(self)
    }

    fn fold_host_mut(&mut self) -> Option<&mut dyn FoldHost> {
        Some(self)
    }

    fn invalidate(&mut self) {
        self.update_display();
    }
}

summary_fold_host!(
    BranchSummaryMessageComponent,
    "Branch summary",
    |this: &Self| this.message.summary.clone()
);

/// The summary row's words: what the summary stands for, and what it saved.
/// `earlier turns` covers summaries from before compaction knew the
/// transcript's turns.
pub(crate) fn summary_parts(message: &CompactionSummaryMessage) -> (String, String) {
    let range = match message.mission_range {
        Some(range) => turns_text(range),
        None => "earlier turns".to_string(),
    };
    let label = format!("Summary of {range}");
    let before = format_tokens(message.tokens_before);
    let fact = match message.tokens_after {
        Some(after) if after >= message.tokens_before && message.tokens_before > 0 => {
            format!("no smaller, {before} tokens before")
        }
        Some(after) if message.tokens_before > 0 => {
            format!("{before} \u{2192} {} tokens", format_tokens(after))
        }
        _ => format!("from {before} tokens"),
    };
    (label, fact)
}

/// `turn 2`, or `turns 1\u{2013}3`.
pub fn turns_text((first, last): (usize, usize)) -> String {
    if first == last {
        format!("turn {first}")
    } else {
        format!("turns {first}\u{2013}{last}")
    }
}

/// The folded summary row, cut like any tool row: the words shorten before
/// the numbers go.
fn summary_row(message: &CompactionSummaryMessage, width: usize) -> Vec<String> {
    if width < 2 {
        return Vec::new();
    }
    let (label, mut fact) = summary_parts(message);
    if 3 + visible_width(&label) + 2 + visible_width(&fact) > width {
        fact = fact.replace(" tokens", "");
    }
    let (what, of) = label.split_once(' ').unwrap_or((label.as_str(), ""));
    let pal = Palette::current();
    let mut spans = vec![Span::raw(" ")];
    spans.extend(crate::tool_row::header_spans(
        crate::tool_row::Mark::Done,
        what,
        &crate::tool_row::HeaderOrigin::default(),
        of,
        &[fact.as_str()],
        &[],
        None,
        width - 1,
        &pal,
    ));
    let used = hoocode_tui_ratatui::spans_width(&spans);
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    vec![hoocode_tui_ratatui::row(spans, width)]
}

/// `CompactionSummaryMessageComponent`: what a compaction kept, folded to
/// the compaction row until expanded.
pub struct CompactionSummaryMessageComponent {
    message: CompactionSummaryMessage,
    markdown_theme: Rc<dyn Fn() -> MarkdownTheme>,
    expanded: bool,
    sheet: BoxComponent,
    fold: FoldState,
    last_header: Vec<usize>,
}

impl CompactionSummaryMessageComponent {
    pub fn new(
        message: CompactionSummaryMessage,
        markdown_theme: Rc<dyn Fn() -> MarkdownTheme>,
    ) -> Self {
        let mut this = Self {
            message,
            markdown_theme,
            expanded: false,
            sheet: BoxComponent::new(1, 1, None),
            fold: FoldState::new("compaction"),
            last_header: Vec::new(),
        };
        this.update_display();
        this
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
        self.update_display();
    }

    /// Whether the block's own toggle (UI-21 P4) is open.
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    fn update_display(&mut self) {
        // The sheet is the expanded view; folded, the message is the
        // compaction row drawn with ratatui.
        let (label, fact) = summary_parts(&self.message);
        let summary_text = format!("{label}  {fact}");
        let body = format!("**{summary_text}**\n\n{}", self.message.summary);
        self.sheet = summary_sheet(
            message_label("compaction"),
            &summary_text,
            &body,
            self.expanded,
            &self.markdown_theme,
        );
    }
}

impl Component for CompactionSummaryMessageComponent {
    fn render(&mut self, width: u16) -> Vec<String> {
        let rows = if self.expanded {
            self.sheet.render(width)
        } else {
            // The row is cut two cells short, for the indicator.
            let room = usize::from(width).saturating_sub(crate::fold::INDICATOR_CELLS);
            summary_row(&self.message, room)
                .into_iter()
                .map(|row| format!("{row}{}", theme().fg("dim", "  ")))
                .collect()
        };
        decorated(
            rows,
            width,
            self.expanded,
            self.fold.focused(),
            &mut self.last_header,
        )
    }

    fn fold_host(&self) -> Option<&dyn FoldHost> {
        Some(self)
    }

    fn fold_host_mut(&mut self) -> Option<&mut dyn FoldHost> {
        Some(self)
    }

    fn invalidate(&mut self) {
        self.update_display();
    }
}

summary_fold_host!(
    CompactionSummaryMessageComponent,
    "Compaction",
    |this: &Self| this.message.summary.clone()
);
