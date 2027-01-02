//! The quit dialogs: the `Quit?` pane with the session's totals (`enter`
//! quits, `esc` stays), and the one for quitting while work runs (`k` stops all
//! of it, `l` keeps the shell jobs).

use std::cell::RefCell;
use std::rc::Rc;

use hoocode_code_task_store::{
    advance_clock_for_tests, task_store, CreateTaskOptions, TaskPatch, TaskSource, TaskStatus,
};
use hoocode_code_tui_app::end_shift::{
    EndShiftCard, EndShiftChoice, EndShiftJobsCard, EndShiftJobsChoice, ShiftDebrief,
};
use hoocode_tui_render::assert_golden;
use hoocode_tui_render::golden::render_golden;
use hoocode_tui_render::Component;

use crate::support::{lock, look, plain, Look};

fn debrief() -> ShiftDebrief {
    ShiftDebrief {
        missions: 2,
        steps: 5,
        input_tokens: 48_200,
        output_tokens: 9_750,
        cost: 1.234,
    }
}

/// Two things the person started run: an agent with two below it, and a shell
/// job.
fn start_work() {
    task_store().clear();
    let start = |title: &str, source, parent_task_id, key: Option<&str>| {
        let task = task_store().create(
            title,
            CreateTaskOptions {
                source: Some(source),
                parent_task_id,
                key: key.map(str::to_string),
                ..CreateTaskOptions::default()
            },
        );
        task_store().update(
            task.id,
            TaskPatch {
                status: Some(TaskStatus::InProgress),
                ..TaskPatch::default()
            },
        );
        task.id
    };
    let top = start("Review cart and tax", TaskSource::Subagent, None, None);
    for title in ["Review src/cart.js", "Review src/tax.js"] {
        start(title, TaskSource::Subagent, Some(top), None);
    }
    start(
        "sh scripts/slow-suite.sh",
        TaskSource::Shell,
        None,
        Some("shell:job-1"),
    );
    advance_clock_for_tests(41_000);
}

/// A card's plain rows at `width` columns.
fn rows(card: &mut impl Component, width: u16) -> Vec<String> {
    plain(&render_golden(card, width))
        .lines()
        .take_while(|line| *line != "--- styles ---")
        .map(str::to_string)
        .collect()
}

#[test]
fn plain_card_shows_the_debrief_and_keys() {
    let _g = lock(Some("dark"));
    let answered = Rc::new(RefCell::new(None));
    let sink = answered.clone();
    let mut card = EndShiftCard::new(
        debrief(),
        Box::new(move |choice| *sink.borrow_mut() = Some(choice)),
    );
    let rows = rows(&mut card, 100);
    assert_eq!(rows.len(), 2, "title, keys: {rows:?}");
    assert!(rows[0].contains("Quit?"), "row 0: {:?}", rows[0]);
    assert!(rows[0].contains("2 messages"), "row 0: {:?}", rows[0]);
    assert!(rows[0].contains("5 tool calls"), "row 0: {:?}", rows[0]);
    assert!(rows[0].contains("$1.234"), "row 0: {:?}", rows[0]);
    assert!(rows[1].contains("enter quit"), "row 1: {:?}", rows[1]);
    assert!(rows[1].contains("esc stay"), "row 1: {:?}", rows[1]);
}

#[test]
fn plain_card_golden() {
    let _g = lock(Some("dark"));
    let mut card = EndShiftCard::new(debrief(), Box::new(|_| {}));
    assert_golden!("end_shift_plain_100", render_golden(&mut card, 100));
}

#[test]
fn plain_card_enter_ends_and_esc_stays() {
    let _g = lock(Some("dark"));
    let answered = Rc::new(RefCell::new(None));
    let sink = answered.clone();
    let mut card = EndShiftCard::new(
        debrief(),
        Box::new(move |choice| *sink.borrow_mut() = Some(choice)),
    );
    card.handle_input("\x1b");
    assert_eq!(*answered.borrow(), Some(EndShiftChoice::Stay));

    let answered = Rc::new(RefCell::new(None));
    let sink = answered.clone();
    let mut card = EndShiftCard::new(
        debrief(),
        Box::new(move |choice| *sink.borrow_mut() = Some(choice)),
    );
    card.handle_input("\r");
    assert_eq!(*answered.borrow(), Some(EndShiftChoice::End));
}

#[test]
fn a_quit_while_work_runs_names_it_and_what_becomes_of_it() {
    let _g = lock(Some("dark"));
    start_work();
    let mut card = EndShiftJobsCard::new(Box::new(|_| {}));
    let rows = rows(&mut card, 100);
    assert!(
        rows[0].contains("3 agents and 1 shell job are running"),
        "{rows:?}"
    );
    assert!(rows[1].contains("◉ Review cart and tax"), "{rows:?}");
    assert!(rows[1].contains("3 agents, will stop"), "{rows:?}");
    assert!(rows[2].contains("◉ slow-suite.sh"), "{rows:?}");
    assert!(rows[2].contains("can keep running"), "{rows:?}");
    assert!(
        rows[3].contains("k stop all, quit · l quit, keep shell jobs · esc stay"),
        "{rows:?}"
    );
    task_store().clear();
}

#[test]
fn jobs_card_golden() {
    let _g = lock(Some("dark"));
    start_work();
    let mut card = EndShiftJobsCard::new(Box::new(|_| {}));
    assert_golden!("end_shift_jobs_100", render_golden(&mut card, 100));
    assert_golden!("end_shift_jobs_60", render_golden(&mut card, 60));
    task_store().clear();
}

#[test]
fn enter_does_not_throw_work_away() {
    let _g = lock(Some("dark"));
    let answered = Rc::new(RefCell::new(None));
    let sink = answered.clone();
    let mut card = EndShiftJobsCard::new(Box::new(move |choice| {
        *sink.borrow_mut() = Some(choice);
    }));
    card.handle_input("\r");
    assert_eq!(*answered.borrow(), None);
}

#[test]
fn jobs_card_keys() {
    let _g = lock(Some("dark"));
    for (key, expected) in [
        ("k", EndShiftJobsChoice::KillAll),
        ("l", EndShiftJobsChoice::LeaveRunning),
        ("\x1b", EndShiftJobsChoice::Stay),
    ] {
        let answered = Rc::new(RefCell::new(None));
        let sink = answered.clone();
        let mut card =
            EndShiftJobsCard::new(Box::new(move |choice| *sink.borrow_mut() = Some(choice)));
        card.handle_input(key);
        assert_eq!(*answered.borrow(), Some(expected), "key {key:?}");
    }
}

/// The quit-with-jobs pane in the light and monochrome looks.
#[test]
fn jobs_card_light_golden() {
    let _g = lock(Some("dark"));
    look(Look::Light);
    start_work();
    let mut card = EndShiftJobsCard::new(Box::new(|_| {}));
    assert_golden!("end_shift_jobs_light_100", render_golden(&mut card, 100));
}

#[test]
fn jobs_card_mono_golden() {
    let _g = lock(Some("dark"));
    look(Look::Mono);
    start_work();
    let mut card = EndShiftJobsCard::new(Box::new(|_| {}));
    assert_golden!("end_shift_jobs_mono_100", render_golden(&mut card, 100));
}
