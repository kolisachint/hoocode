//! The row a finished background shell job leaves in the transcript.
//!
//! When the agent is idle, a completion wakes it with a short prompt
//! (`JOB_WAKE_MESSAGE`), which starts a run like a background subagent's
//! result does. The prompt is not something a person typed, so the turn has
//! no `›` header: this one dim row stands for it, aligned like a background
//! notice's head.
//!
//! ```text
//!  ● shell jobs finished
//! ```
//!
//! It carries no job's state: the task panel's Shell tab has each job's row,
//! and the notices the model call carries have the details.

use hoocode_code_tui_theme::theme;
use hoocode_tui_render::Component;
use hoocode_tui_util::truncate_to_width;

use crate::fold::ELLIPSIS;

/// The one-row stand-in for a shell job wake prompt.
#[derive(Debug, Default)]
pub struct ShellWakeComponent;

impl ShellWakeComponent {
    pub fn new() -> Self {
        Self
    }
}

impl Component for ShellWakeComponent {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn render(&mut self, width: u16) -> Vec<String> {
        let t = theme();
        // The mark is neutral, not the done green: the wake names no job's
        // outcome. The words are a fact, so they are dim.
        let row = format!(
            " {} {}",
            t.fg("muted", "●"),
            t.fg("dim", "shell jobs finished")
        );
        vec![truncate_to_width(&row, width as usize, ELLIPSIS, false)]
    }
}
