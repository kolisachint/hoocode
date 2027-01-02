//! The task pane: one list for everything that runs.
//!
//! The store is process-global, so every test holds [`lock`] and starts from
//! a cleared store.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use hoocode_code_task_store::{
    advance_clock_for_tests, task_store, CreateTaskOptions, RowAction, TaskAgentKind,
    TaskAgentPatch, TaskPatch, TaskSource, TaskStatus,
};
use hoocode_code_tui_theme::init_theme;
use hoocode_code_tui_widgets::task_list::{Place, TaskList};
use hoocode_code_tui_widgets::task_panel::{PanelEvent, TaskPanelComponent};
use hoocode_tui_render::Component;
use hoocode_tui_util::visible_width;

static LOCK: Mutex<()> = Mutex::new(());

const UP: &str = "\x1b[A";
const DOWN: &str = "\x1b[B";
const RIGHT: &str = "\x1b[C";
const LEFT: &str = "\x1b[D";

fn lock() -> MutexGuard<'static, ()> {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    init_theme(Some("dark"), false);
    hoocode_code_tui_keybindings::AppKeybindingsManager::default().install();
    task_store().clear();
    guard
}

fn strip(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out.trim_end().to_string()
}

fn draw(panel: &mut TaskPanelComponent, width: u16) -> Vec<String> {
    let rows = panel.render(width);
    for row in &rows {
        assert!(visible_width(row) <= usize::from(width), "{row:?}");
    }
    rows.iter().map(|row| strip(row)).collect()
}

/// A pane as tall as it gets, so a test sees every row.
fn pane() -> TaskPanelComponent {
    let mut panel = TaskPanelComponent::new();
    panel.set_screen_rows(60);
    panel
}

fn opened() -> TaskPanelComponent {
    let mut panel = pane();
    assert!(panel.enter_from_below());
    panel.set_focused(true);
    panel
}

fn set(id: u64, status: TaskStatus) {
    task_store().update(
        id,
        TaskPatch {
            status: Some(status),
            ..Default::default()
        },
    );
}

/// A running agent, its run named after its title.
fn agent(title: &str, parent: Option<u64>, activity: &str) -> u64 {
    let run = format!("run:{title}");
    let id = task_store()
        .create(
            title,
            CreateTaskOptions {
                source: Some(TaskSource::Subagent),
                subagent_mode: Some("general-purpose".into()),
                agent: Some(run.clone()),
                parent_task_id: parent,
                ..Default::default()
            },
        )
        .id;
    task_store().upsert_agent(
        &run,
        title,
        TaskAgentKind::Subagent,
        TaskAgentPatch {
            activity: Some(activity.into()),
            ..Default::default()
        },
    );
    set(id, TaskStatus::InProgress);
    id
}

fn say(title: &str, activity: &str) {
    task_store().patch_agent(
        &format!("run:{title}"),
        TaskAgentPatch {
            activity: Some(activity.into()),
            ..Default::default()
        },
    );
}

fn keyed(key: &str, title: &str, source: TaskSource, patch: TaskPatch) -> u64 {
    task_store()
        .upsert_keyed(
            key,
            title,
            CreateTaskOptions {
                source: Some(source),
                key: Some(key.into()),
                log_path: (source == TaskSource::Shell).then(|| "/tmp/job.log".into()),
                ..Default::default()
            },
            patch,
        )
        .id
}

fn shell(command: &str) -> u64 {
    keyed(
        &format!("shell:{command}"),
        command,
        TaskSource::Shell,
        TaskPatch {
            status: Some(TaskStatus::InProgress),
            action: Some(Some(RowAction::Abort)),
            ..Default::default()
        },
    )
}

/// Two reviews, one of them with two agents inside (one of those with one of
/// its own), and a shell job.
fn busy() -> (u64, u64, u64, u64) {
    let cart = agent("Review cart and tax", None, "starting an agent");
    let file = agent("Review src/cart.js", Some(cart), "starting an agent");
    let find = agent("Find where cart.js is used", Some(file), "reading a");
    set(find, TaskStatus::Done);
    let stock = agent("Review checkout and stock", None, "reading src/stock.js");
    shell("cd /w && sh scripts/slow-suite.sh > out.txt");
    (cart, file, find, stock)
}

#[test]
fn at_rest_it_has_one_row_for_each_thing_the_person_started() {
    let _g = lock();
    busy();
    let rows = draw(&mut pane(), 100);
    assert!(
        rows[0].starts_with(" Tasks  3 agents · 1 shell job"),
        "every level counts: {rows:#?}"
    );
    assert!(
        rows[0].ends_with("↑ open · ctrl+x 1-3 go to"),
        "{}",
        rows[0]
    );
    assert_eq!(rows.len(), 4, "{rows:#?}");
    assert!(rows[1].starts_with("   1 ◉ Review cart and tax"));
    assert!(rows[1].contains("1 of 2 done · starting an agent"));
    assert!(rows[2].starts_with("   2 ◉ Review checkout and stock"));
    assert!(rows[2].contains("reading src/stock.js"));
    assert!(rows[3].starts_with("   3 ◉ slow-suite.sh"), "{}", rows[3]);
    assert!(rows[3].contains("no output yet"));
    assert!(!rows.concat().contains("general-purpose"));
}

#[test]
fn a_narrow_row_keeps_the_count_and_drops_the_activity() {
    let _g = lock();
    busy();
    let rows = draw(&mut pane(), 60);
    assert!(rows[1].contains("1 of 2 done"));
    assert!(!rows[1].contains("starting"));
    assert!(rows[2].contains("Review checkout and…"), "{}", rows[2]);
}

#[test]
fn the_newest_thing_inside_is_what_a_row_says() {
    let _g = lock();
    let top = agent("Fix the tax", None, "starting an agent");
    agent("One", Some(top), "reading one.js");
    agent("Two", Some(top), "reading two.js");
    advance_clock_for_tests(1_000);
    say("One", "running npm test");
    let rows = draw(&mut pane(), 100);
    assert!(
        rows[1].contains("0 of 2 done · running npm test"),
        "{}",
        rows[1]
    );
}

#[test]
fn a_shell_row_says_its_last_line() {
    let _g = lock();
    let id = shell("python3 -m http.server 8306");
    let mut panel = pane();
    panel.set_job_lines(HashMap::from([(id, "GET / 200".to_string())]));
    let rows = draw(&mut panel, 100);
    assert!(rows[1].contains("http.server 8306") && rows[1].contains("GET / 200"));
}

#[test]
fn what_ended_stays_until_the_reply_does() {
    let _g = lock();
    let (cart, file, _, stock) = busy();
    for id in [file, cart, stock] {
        set(id, TaskStatus::Done);
    }
    let mut panel = pane();
    panel.set_reply_open(true);
    let rows = draw(&mut panel, 100);
    assert_eq!(rows.len(), 4, "{rows:#?}");
    assert!(rows[1].contains("● Review cart and tax"));
    assert!(rows[1].contains("done · 3 agents"));

    panel.set_reply_open(false);
    let rows = draw(&mut panel, 100);
    assert!(
        rows[0].starts_with(" Tasks  1 running · 4 done"),
        "{}",
        rows[0]
    );
    assert_eq!(rows.len(), 2);
    // The job keeps the number it had.
    assert!(rows[1].starts_with("   3 ◉ slow-suite.sh"), "{}", rows[1]);

    // Opening it brings the rest back.
    assert!(panel.enter_from_below());
    panel.set_focused(true);
    let rows = draw(&mut panel, 100);
    assert!(rows.iter().any(|r| r.contains("1 ● Review cart and tax")));
}

#[test]
fn nothing_running_draws_nothing() {
    let _g = lock();
    let mut panel = pane();
    assert!(draw(&mut panel, 100).is_empty());
    assert!(!panel.can_take_up());
    let id = agent("Look", None, "reading a");
    set(id, TaskStatus::Done);
    assert!(draw(&mut panel, 100).is_empty());
    assert!(!panel.can_take_up(), "Up stays the prompt's history");
    assert!(panel.can_focus(), "but it can still be opened");
}

#[test]
fn one_branch_opens_at_a_time() {
    let _g = lock();
    let (cart, _, _, stock) = busy();
    agent("Check the stock", Some(stock), "reading b");
    let mut panel = opened();
    let rows = draw(&mut panel, 100);
    assert!(rows[0].starts_with("  Tasks   4 agents"), "{}", rows[0]);
    assert!(rows[1].contains("Review cart and tax") && rows[1].contains('▸'));
    panel.handle_input(UP);
    panel.handle_input(UP);
    assert_eq!(panel.picked(), Some(cart));
    panel.handle_input(RIGHT);
    let rows = draw(&mut panel, 100);
    assert!(
        rows[1].starts_with(" › 1 ◉ Review cart and tax"),
        "{}",
        rows[1]
    );
    assert!(
        rows[2].starts_with("       ◉ Review src/cart.js"),
        "{}",
        rows[2]
    );
    assert!(rows[3].starts_with("         ● Find where cart.js is used"));
    // Opening the other one folds the first.
    for _ in 0..3 {
        panel.handle_input(DOWN);
    }
    assert_eq!(panel.picked(), Some(stock));
    panel.handle_input(RIGHT);
    let text = draw(&mut panel, 100).join("\n");
    assert!(text.contains("Check the stock") && !text.contains("src/cart.js"));
}

#[test]
fn left_folds_the_branch_and_picks_its_top_row() {
    let _g = lock();
    let (cart, file, ..) = busy();
    let mut panel = opened();
    panel.handle_input(UP);
    panel.handle_input(UP);
    panel.handle_input(RIGHT);
    panel.handle_input(DOWN);
    assert_eq!(panel.picked(), Some(file));
    panel.handle_input(LEFT);
    assert_eq!(panel.picked(), Some(cart));
    assert!(!draw(&mut panel, 100).join("\n").contains("src/cart.js"));
}

#[test]
fn enter_goes_in_at_any_level_and_x_twice_stops() {
    let _g = lock();
    let (_, file, ..) = busy();
    let mut panel = opened();
    panel.handle_input(UP);
    panel.handle_input(UP);
    panel.handle_input(RIGHT);
    panel.handle_input(DOWN);
    panel.handle_input("\r");
    assert_eq!(
        panel.take_events(),
        vec![PanelEvent::Open { task_id: file }]
    );
    panel.handle_input("x");
    assert!(panel.take_events().is_empty());
    assert!(draw(&mut panel, 100)[2].contains("press x again to stop it"));
    panel.handle_input("x");
    assert_eq!(
        panel.take_events(),
        vec![PanelEvent::Cancel {
            run_id: "run:Review src/cart.js".into()
        }]
    );
    // Esc takes the question back and stays; a second one leaves.
    panel.handle_input("x");
    panel.handle_input("\x1b");
    assert!(panel.take_events().is_empty());
    panel.handle_input("\x1b");
    assert_eq!(panel.take_events(), vec![PanelEvent::Exit]);
}

#[test]
fn down_past_the_last_row_goes_back_to_the_prompt() {
    let _g = lock();
    busy();
    let mut panel = opened();
    panel.handle_input(DOWN);
    assert!(panel.take_exit());
}

#[test]
fn an_unused_letter_is_typed_into_the_prompt() {
    let _g = lock();
    busy();
    let mut panel = opened();
    panel.handle_input("h");
    assert_eq!(panel.take_typed().as_deref(), Some("h"));
}

#[test]
fn a_question_goes_to_the_top_and_says_what_it_asks() {
    let _g = lock();
    let first = agent("First", None, "reading a");
    let second = agent("Second", None, "starting an agent");
    agent("Deep", Some(second), "asks: run a command");
    let mut panel = pane();
    let rows = draw(&mut panel, 100);
    assert!(
        rows[0].starts_with(" Tasks  1 needs you · 3 agents"),
        "{}",
        rows[0]
    );
    assert!(rows[1].starts_with("   2 ◌ Second"), "it keeps its number");
    assert!(rows[1].contains("asks: run a command"));
    assert_eq!(panel.task_at(1), Some(first));
    assert_eq!(panel.task_at(2), Some(second));
}

#[test]
fn a_sign_in_shows_at_rest_and_quiet_rows_only_when_open() {
    let _g = lock();
    agent("Review", None, "reading a");
    keyed(
        "mcp-server:linear",
        "linear",
        TaskSource::Mcp,
        TaskPatch {
            action: Some(Some(RowAction::Login)),
            ..Default::default()
        },
    );
    keyed(
        "mcp-server:docs",
        "docs",
        TaskSource::Mcp,
        TaskPatch {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    );
    keyed(
        "schedule:1",
        "check the build",
        TaskSource::Schedule,
        TaskPatch::default(),
    );
    let rows = draw(&mut pane(), 100);
    assert_eq!(rows.len(), 3, "{rows:#?}");
    assert!(rows[1].contains("◌ linear") && rows[1].contains("sign in to use it"));
    let mut panel = opened();
    let text = draw(&mut panel, 100).join("\n");
    assert!(text.contains("docs") && text.contains("check the build"));
}

#[test]
fn numbers_hold_and_start_again_when_the_list_empties() {
    let _g = lock();
    let one = agent("One", None, "");
    let two = agent("Two", None, "");
    let mut panel = pane();
    assert_eq!(panel.task_at(2), Some(two));
    task_store().remove(one);
    let three = agent("Three", None, "");
    assert_eq!(panel.task_at(1), None, "a number is not given twice");
    assert_eq!(panel.task_at(2), Some(two));
    assert_eq!(panel.task_at(3), Some(three));
    task_store().clear();
    draw(&mut panel, 100);
    let again = agent("Again", None, "");
    assert_eq!(panel.task_at(1), Some(again));
}

#[test]
fn inside_an_agent_it_lists_what_that_agent_started() {
    let _g = lock();
    let (cart, file, find, stock) = busy();
    let other = agent("Review src/tax.js", Some(cart), "reading tax");
    let mut panel = pane();
    panel.set_place(Place::Inside(cart));
    let rows = draw(&mut panel, 100);
    assert!(rows[0].starts_with(" Inside this agent"), "{}", rows[0]);
    assert!(rows[1].starts_with("   1 ◉ Review src/cart.js"));
    assert!(rows[2].starts_with("   2 ◉ Review src/tax.js"));
    assert_eq!(rows.len(), 3);
    assert_eq!(panel.task_at(2), Some(other));
    // Beside: the same level only, and round again.
    assert_eq!(panel.next_beside(file), Some(other));
    assert_eq!(panel.next_beside(other), Some(file));
    assert_eq!(panel.next_beside(find), None);
    let after_stock = panel.next_beside(stock);
    assert!(after_stock.is_some_and(|id| id != cart), "the shell job");
    // What ended inside it still shows.
    panel.set_place(Place::Inside(file));
    assert!(draw(&mut panel, 100)[1].contains("● Find where cart.js is used"));
}

#[test]
fn the_path_and_the_counts_come_from_the_same_list() {
    let _g = lock();
    let (_, _, find, _) = busy();
    let list = TaskList::read(task_store());
    assert_eq!(
        list.path_titles(find),
        [
            "Review cart and tax",
            "Review src/cart.js",
            "Find where cart.js is used"
        ]
    );
    let counts = list.counts(Place::Main);
    assert_eq!(counts.running_words(), "3 agents and 1 shell job");
    assert_eq!(counts.stoppable_words(), "3 agents");
}

#[test]
fn a_failed_row_says_why() {
    let _g = lock();
    let id = agent("Read the page", None, "");
    task_store().update(
        id,
        TaskPatch {
            status: Some(TaskStatus::Failed),
            note: Some(Some("403 model is off".into())),
            ..Default::default()
        },
    );
    let mut panel = pane();
    panel.set_reply_open(true);
    let rows = draw(&mut panel, 100);
    assert!(rows[1].contains("⊗ Read the page"));
    assert!(rows[1].contains("403 model is off"));
}

#[test]
fn the_plan_is_one_row_at_rest_and_whole_when_open() {
    let _g = lock();
    let store = task_store();
    let done = store
        .create("Read the code", CreateTaskOptions::default())
        .id;
    let now = store
        .create("Find why the total is wrong", CreateTaskOptions::default())
        .id;
    store.create("Fix it", CreateTaskOptions::default());
    set(done, TaskStatus::Done);
    set(now, TaskStatus::InProgress);
    agent("Look", None, "reading a");
    let rows = draw(&mut pane(), 100);
    assert_eq!(rows[1], "   plan 1/3  Find why the total is wrong");
    let text = draw(&mut opened(), 100).join("\n");
    for step in [
        "● Read the code",
        "◉ Find why the total is wrong",
        "○ Fix it",
    ] {
        assert!(text.contains(step), "{text}");
    }
}

#[test]
fn many_rows_are_windowed_and_counted() {
    let _g = lock();
    for i in 0..9 {
        agent(&format!("Task {i}"), None, "");
    }
    let mut panel = TaskPanelComponent::new();
    panel.set_screen_rows(40);
    let rows = draw(&mut panel, 100);
    assert_eq!(rows.len(), 1 + 6 + 1, "{rows:#?}");
    assert!(rows[7].contains("3 more"));
}
