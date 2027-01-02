//! What an agent was told, as the first row inside it: one row
//! (` › Review src/cart.js. Start one agent that…  12 lines ▸`), so the
//! agent's own work is in view. It opens in place to the whole text.

use hoocode_tui_ratatui::Palette;
use hoocode_tui_render::{fresh_stamp, Component, Fold, FoldHost};
use hoocode_tui_util::{truncate_at_word, visible_width};

use crate::fold::{decorate_header, FoldState, INDICATOR_CELLS};
use crate::user_message::{user_band_rows, USER_INDENT};

#[derive(Debug)]
pub struct BriefComponent {
    text: String,
    expanded: bool,
    fold: FoldState,
    rev: u64,
    /// The width of the last render, which decides whether one row holds it all.
    width: usize,
}

impl BriefComponent {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.trim().to_string(),
            expanded: false,
            fold: FoldState::new("brief"),
            rev: fresh_stamp(),
            width: 0,
        }
    }

    fn lines(&self) -> usize {
        self.text.lines().filter(|l| !l.trim().is_empty()).count()
    }

    fn can_open(&self) -> bool {
        self.lines() > 1 || visible_width(&self.text) + USER_INDENT + 1 > self.width
    }

    /// The folded row: the start of the text and how long it is.
    fn summary(&self, width: usize) -> String {
        let flat = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let n = self.lines();
        let size = match n {
            0 | 1 => String::new(),
            _ => format!("  {n} lines"),
        };
        let room = width.saturating_sub(USER_INDENT + 1 + INDICATOR_CELLS + visible_width(&size));
        format!("{}{size}", truncate_at_word(&flat, room))
    }
}

impl Component for BriefComponent {
    fn render_stamp(&self) -> Option<u64> {
        Some(self.rev)
    }

    fn render(&mut self, width: u16) -> Vec<String> {
        let width = usize::from(width);
        self.width = width;
        let palette = Palette::current();
        let can_open = self.can_open();
        let mut rows = if self.expanded || !can_open {
            user_band_rows(&self.text, width, &palette)
        } else {
            user_band_rows(&self.summary(width), width, &palette)
        };
        decorate_header(
            &mut rows,
            &[0],
            can_open,
            self.expanded,
            self.fold.focused(),
            width,
            &palette,
        );
        rows
    }

    fn fold_host(&self) -> Option<&dyn FoldHost> {
        Some(self)
    }

    fn fold_host_mut(&mut self) -> Option<&mut dyn FoldHost> {
        Some(self)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

impl FoldHost for BriefComponent {
    fn folds(&self) -> Vec<Fold> {
        vec![Fold {
            id: self.fold.id().to_string(),
            label: "What it was told".to_string(),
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
        self.expanded = expanded;
        self.rev = fresh_stamp();
        true
    }

    fn set_fold_focus(&mut self, id: Option<&str>) {
        self.fold.set_focus(id);
        self.rev = fresh_stamp();
    }

    fn fold_text(&self, id: &str) -> Option<String> {
        self.fold.is(id).then(|| self.text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_tui_util::strip_vt_control_characters;

    fn plain(brief: &mut BriefComponent, width: u16) -> Vec<String> {
        brief
            .render(width)
            .iter()
            .map(|row| strip_vt_control_characters(row).trim_end().to_string())
            .collect()
    }

    #[test]
    fn a_long_brief_is_one_row_that_opens() {
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let mut brief = BriefComponent::new(
            "Review src/cart.js.\nStart one agent that maps its usage.\nThen report.",
        );
        let rows = plain(&mut brief, 60);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].starts_with(" › Review src/cart.js."), "{rows:?}");
        assert!(rows[0].ends_with("3 lines ▸"), "{rows:?}");
        let id = brief.folds()[0].id.clone();
        assert!(brief.set_fold_expanded(&id, true));
        assert_eq!(plain(&mut brief, 60).len(), 3);
    }

    #[test]
    fn a_short_brief_has_nothing_to_open() {
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let mut brief = BriefComponent::new("Run the tests.");
        assert_eq!(plain(&mut brief, 60), [" › Run the tests."]);
        assert!(!brief.folds()[0].can_open);
    }
}
