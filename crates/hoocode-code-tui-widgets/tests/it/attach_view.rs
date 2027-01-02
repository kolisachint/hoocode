//! The view inside a task: the path and the state above it, and the keys where
//! the prompt was.

use hoocode_code_tui_widgets::attach_view::{AttachHeader, AttachPrompt, InsideKey};
use hoocode_code_tui_widgets::task_list::ItemState;
use hoocode_tui_render::golden::render_golden;
use hoocode_tui_render::{assert_golden, Component};

use crate::support::{lock, strip_all};

fn header(path: &[&str]) -> AttachHeader {
    let mut header = AttachHeader::new(path.iter().map(|s| s.to_string()).collect());
    header.set_state(ItemState::Working, "1 of 2 done · 36s");
    header
}

#[test]
fn the_header_says_where_the_view_is_and_how_the_task_stands() {
    let _g = lock();
    let mut header = header(&["Review cart and tax", "Review src/cart.js"]);
    let shown = strip_all(&header.render(100));
    let rows: Vec<&str> = shown.lines().map(str::trim_end).collect();
    assert_eq!(
        rows[0], " main › Review cart and tax › Review src/cart.js",
        "{rows:?}"
    );
    assert_eq!(rows[1], " ◉ 1 of 2 done · 36s", "{rows:?}");
    assert_golden!("attach_header_100", render_golden(&mut header, 100));
}

#[test]
fn a_long_path_loses_its_middle_and_keeps_its_end() {
    let _g = lock();
    let mut header = header(&[
        "Review cart and tax",
        "Review src/cart.js",
        "Run check.sh on cart.js",
    ]);
    let shown = strip_all(&header.render(60));
    let first = shown.lines().next().unwrap_or_default().trim_end();
    assert_eq!(
        first,
        " main › … › Review src/cart.js › Run check.sh on cart.js"
    );
    for width in [4_u16, 12, 30] {
        for row in header.render(width) {
            let row = strip_all(&[row]);
            assert!(
                row.trim_end().chars().count() <= usize::from(width),
                "width {width}: {row:?}"
            );
        }
    }
}

#[test]
fn a_shell_job_shows_its_whole_command() {
    let _g = lock();
    let mut header = header(&["slow-suite.sh"]);
    header.set_command("cd app && sh scripts/slow-suite.sh");
    let shown = strip_all(&header.render(60));
    assert!(
        shown.contains("   $ cd app && sh scripts/slow-suite.sh"),
        "{shown}"
    );
}

#[test]
fn the_keys_name_only_what_works_now() {
    let _g = lock();
    let mut prompt = AttachPrompt::new();
    assert_eq!(strip_all(&prompt.render(100)).trim(), "esc up");
    prompt.set_choices(true, true, 2);
    assert_eq!(
        strip_all(&prompt.render(100)).trim(),
        "esc up · tab next one · ctrl+x 1-2 go in · x stop this one"
    );
    assert_golden!("attach_prompt_100", render_golden(&mut prompt, 100));
    let mut output = AttachPrompt::for_output();
    output.set_choices(true, false, 0);
    assert_eq!(
        strip_all(&output.render(100)).trim(),
        "esc up · y copy output · x stop it"
    );
}

#[test]
fn stopping_takes_two_presses() {
    let _g = lock();
    let mut prompt = AttachPrompt::new();
    prompt.handle_input("x");
    assert!(prompt.take_asked().is_empty(), "nothing runs to be stopped");
    prompt.set_choices(true, false, 0);
    prompt.handle_input("x");
    assert!(prompt.take_asked().is_empty());
    assert!(strip_all(&prompt.render(60)).contains("x again to stop it"));
    // Esc takes the question back, and only that.
    prompt.handle_input("\x1b");
    assert!(prompt.take_asked().is_empty());
    prompt.handle_input("x");
    prompt.handle_input("x");
    assert_eq!(prompt.take_asked(), [InsideKey::Stop]);
}

#[test]
fn escape_goes_up_and_the_clear_and_exit_keys_go_to_the_main_chat() {
    let _g = lock();
    for (key, asked) in [
        ("\x1b", InsideKey::Up),
        ("\t", InsideKey::Next),
        ("\x03", InsideKey::Main),
        ("\x04", InsideKey::Main),
    ] {
        let mut prompt = AttachPrompt::new();
        prompt.handle_input("a");
        assert!(prompt.take_asked().is_empty(), "typing does nothing here");
        prompt.handle_input(key);
        assert_eq!(prompt.take_asked(), [asked], "{key:?}");
        assert!(prompt.take_asked().is_empty(), "one press, one answer");
    }
}
