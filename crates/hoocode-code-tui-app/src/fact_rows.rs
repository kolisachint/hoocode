//! What a command answers with in the chat when it has several facts: a title,
//! then one row for each fact, the label dim in its own column. A value longer
//! than the row goes on under itself, never under the label.

use hoocode_code_tui_theme::theme;
use hoocode_tui_render::Component;
use hoocode_tui_util::{truncate_at_word, visible_width, wrap_text_with_ansi};

/// The column of the title, and of the labels under it.
const INDENT: usize = 1;
const LABEL_INDENT: usize = 3;

pub struct FactRows {
    /// The bold word, and what it is about: `Session`, `fix-checkout`.
    title: (String, String),
    rows: Vec<(&'static str, String)>,
}

impl FactRows {
    pub fn new(title: &str, about: &str, rows: Vec<(&'static str, String)>) -> Self {
        Self {
            title: (title.to_string(), about.to_string()),
            rows,
        }
    }
}

impl Component for FactRows {
    fn render(&mut self, width: u16) -> Vec<String> {
        let width = usize::from(width);
        let t = theme();
        let label_width = self.rows.iter().map(|(label, _)| visible_width(label));
        let value_at = LABEL_INDENT + label_width.max().unwrap_or(0) + 2;
        let room = width.saturating_sub(value_at + 1).max(1);
        let title = format!(
            "{}{} {}",
            " ".repeat(INDENT),
            t.bold(&self.title.0),
            self.title.1
        );
        let mut out = vec![title];
        for (label, value) in &self.rows {
            let gap = " ".repeat(value_at - LABEL_INDENT - visible_width(label));
            let lines = wrap_text_with_ansi(value, room);
            for (i, line) in lines.iter().enumerate() {
                out.push(if i == 0 {
                    let label = t.fg("dim", label);
                    format!("{}{label}{gap}{line}", " ".repeat(LABEL_INDENT))
                } else {
                    format!("{}{line}", " ".repeat(value_at))
                });
            }
        }
        out.into_iter()
            .map(|line| truncate_at_word(&line, width))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(width: u16) -> Vec<String> {
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let file = "~/.hoocode/sessions/--work-shopfront--/2027-01-02T08-19-31-637Z_01a2d57b.jsonl";
        let rows = vec![
            ("File", file.to_string()),
            ("Messages", "1 from you".to_string()),
        ];
        FactRows::new("Session", "fix-checkout", rows)
            .render(width)
            .iter()
            .map(|row| hoocode_tui_util::strip_vt_control_characters(row))
            .collect()
    }

    #[test]
    fn a_long_value_goes_on_under_itself() {
        let rows = shown(60);
        assert_eq!(rows[0], " Session fix-checkout");
        assert!(rows[1].starts_with("   File      ~/.hoocode/"), "{rows:?}");
        assert!(rows[2].starts_with("             "), "{rows:?}");
        assert_eq!(rows[rows.len() - 1], "   Messages  1 from you");
        let file: String = rows[1..rows.len() - 1]
            .iter()
            .map(|r| r.chars().skip(13).collect::<String>())
            .collect();
        assert!(
            file.ends_with("_01a2d57b.jsonl"),
            "nothing is left out: {file}"
        );
        assert!(rows.iter().all(|row| visible_width(row) <= 60), "{rows:?}");
    }

    #[test]
    fn a_wide_screen_keeps_one_row_for_each_fact() {
        assert_eq!(shown(120).len(), 3);
    }
}
