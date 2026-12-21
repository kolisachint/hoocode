//! The thinking-level picker shows a description for every level, `max` included.

use hoocode_code_tui_selectors::small_selectors::{thinking_level_description, thinking_selector};
use hoocode_tui_render::Component;

use crate::support::{lock, strip};

#[test]
fn max_level_has_a_description() {
    assert_eq!(thinking_level_description("max"), Some("Maximum reasoning"));
    assert_eq!(
        thinking_level_description("xhigh"),
        Some("Extra deep reasoning (~32k tokens)")
    );
}

#[test]
fn selector_shows_the_max_description_when_max_is_offered() {
    let _guard = lock();
    let mut picker = thinking_selector("max", &["off", "high", "xhigh", "max"]);
    let out = strip(&picker.render(120));
    assert!(out.contains("max"), "level name missing:\n{out}");
    assert!(
        out.contains("Maximum reasoning"),
        "max description missing:\n{out}"
    );
}
