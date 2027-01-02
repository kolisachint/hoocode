//! The row a command leaves in the chat when it changed something:
//! ` ● Timer set: check the build  every 30 min`. It stays, so the answer can
//! be read again after the next message.

use hoocode_code_tui_widgets::tool_row::Mark;
use hoocode_tui_ratatui::core::text::Span;
use hoocode_tui_ratatui::{row, spans_width, truncate_spans, Palette};
use hoocode_tui_render::Component;

use hoocode_code_tui_widgets::fold::ELLIPSIS;

/// One command's answer: what changed, and the fact about it.
pub struct AnswerRow {
    what: String,
    fact: String,
}

impl AnswerRow {
    pub fn new(what: &str, fact: &str) -> Self {
        let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        Self {
            what: one_line(what),
            fact: one_line(fact),
        }
    }
}

/// Whether `component` is such a row.
pub fn is_answer_row(component: &dyn Component) -> bool {
    component
        .as_any()
        .is_some_and(|any| any.downcast_ref::<AnswerRow>().is_some())
}

impl Component for AnswerRow {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn render(&mut self, width: u16) -> Vec<String> {
        let width = usize::from(width);
        if width == 0 {
            return Vec::new();
        }
        let pal = Palette::current();
        let mut fact = Vec::new();
        if !self.fact.is_empty() {
            fact.push(Span::raw("  "));
            fact.push(Span::styled(self.fact.clone(), pal.dim()));
        }
        // The fact stays whole while the words can give way.
        let room = width.saturating_sub(3 + spans_width(&fact)).max(1);
        let words = vec![Span::styled(self.what.clone(), pal.ink())];
        let mut spans = vec![Span::raw(" "), Mark::Done.span(&pal), Span::raw(" ")];
        spans.extend(truncate_spans(words, room, ELLIPSIS));
        spans.extend(fact);
        vec![row(truncate_spans(spans, width, ELLIPSIS), width)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(what: &str, fact: &str, width: u16) -> String {
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let rows = AnswerRow::new(what, fact).render(width);
        hoocode_tui_util::strip_vt_control_characters(&rows[0])
            .trim_end()
            .to_string()
    }

    #[test]
    fn an_answer_is_one_row_and_keeps_its_fact() {
        assert_eq!(
            shown("Timer set: check the build", "every 30 min", 100),
            " ● Timer set: check the build  every 30 min"
        );
        assert_eq!(
            shown("This session is now called checkout-fix", "", 100),
            " ● This session is now called checkout-fix"
        );
        let narrow = shown(
            "Timer set: check the nightly build of main",
            "every 30 min",
            40,
        );
        assert!(narrow.ends_with("  every 30 min"), "{narrow}");
        assert!(narrow.contains('…'), "{narrow}");
    }
}
