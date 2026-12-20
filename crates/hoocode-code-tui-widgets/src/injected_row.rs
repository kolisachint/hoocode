//! The row an injected message leaves in the transcript.
//!
//! The agent loop injects some user messages itself: a finished shell job's
//! wake (`JOB_WAKE_MESSAGE`), a background tool's result whose body carries no
//! run handle, and a background tool that failed unexpectedly. Each starts a
//! run, but the person did not type it, so its turn has no `›` header: this
//! one dim row stands for it, aligned like a background notice's head.
//!
//! ```text
//!  ● shell jobs finished
//!  ● Agent finished
//!  ⊗ Agent failed
//!  ⊗ background tool failed: task panicked
//! ```
//!
//! It carries no run's state beyond the mark: the task panel has each job's
//! and each run's row, and the notices the model call carries have the details.

use hoocode_code_tui_theme::theme;
use hoocode_tui_render::Component;
use hoocode_tui_util::truncate_to_width;

use crate::fold::ELLIPSIS;

/// The mark of an injected row. The finished mark is neutral, not the done
/// green: an injected message names no outcome. The failed mark is the
/// failure red, which the colour rules allow on `⊗`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectedMark {
    Finished,
    Failed,
}

/// The one-row stand-in for an injected message.
#[derive(Debug)]
pub struct InjectedRowComponent {
    mark: InjectedMark,
    label: String,
}

impl InjectedRowComponent {
    pub fn new(mark: InjectedMark, label: impl Into<String>) -> Self {
        Self {
            mark,
            label: label.into(),
        }
    }
}

impl Component for InjectedRowComponent {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn render(&mut self, width: u16) -> Vec<String> {
        let t = theme();
        let (glyph, tone) = match self.mark {
            InjectedMark::Finished => ("●", "muted"),
            InjectedMark::Failed => ("⊗", "error"),
        };
        // The words are a fact, so they are dim.
        let row = format!(" {} {}", t.fg(tone, glyph), t.fg("dim", &self.label));
        vec![truncate_to_width(&row, width as usize, ELLIPSIS, false)]
    }
}
