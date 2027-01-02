//! The chat row of a call that stands for work: an agent, a picture or clip, a
//! shell job in the background. It is one row that says what the work is, and
//! how it ended when it has.

use std::cell::RefCell;
use std::rc::Rc;

use hoocode_ai_types::Content;
use hoocode_code_task_store::{
    advance_clock_for_tests, task_store, CreateTaskOptions, TaskPatch, TaskSource, TaskStatus,
};
use hoocode_code_tui_widgets::tool_chain::{ChainState, ToolChainComponent};
use hoocode_code_tui_widgets::tool_execution::{
    ToolExecutionComponent, ToolExecutionOptions, WorkEnd,
};
use hoocode_code_tui_widgets::tool_signal::ToolResult;
use hoocode_code_tui_widgets::tools::registered_tool_definition;
use hoocode_tui_render::Component;
use serde_json::{json, Value};

use crate::support::{lock, strip_all};

type Block = Rc<RefCell<ToolExecutionComponent>>;

fn call(tool: &str, id: &str, args: Value, details: Value) -> Block {
    let mut block = ToolExecutionComponent::new(
        tool,
        id,
        args,
        ToolExecutionOptions::default(),
        Some(registered_tool_definition(tool)),
        "/repo",
    );
    block.mark_execution_started();
    block.set_args_complete();
    block.update_result(
        ToolResult {
            content: vec![Content::text("Started in the background.")],
            details,
            is_error: false,
        },
        false,
    );
    Rc::new(RefCell::new(block))
}

fn background(tool: &str, id: &str, args: Value) -> Block {
    call(
        tool,
        id,
        args,
        json!({"background": true, "status": "running"}),
    )
}

fn rows(block: &Block, width: u16) -> Vec<String> {
    let mut chain = ToolChainComponent::new();
    chain.add(block.clone());
    chain.close(ChainState::Done);
    strip_all(&chain.render(width))
        .lines()
        .map(|row| row.trim_end().to_string())
        .filter(|row| !row.is_empty())
        .collect()
}

fn work(id: &str, source: TaskSource, title: &str, model: &str) -> u64 {
    let row = task_store().create(
        title,
        CreateTaskOptions {
            source: Some(source),
            subagent_mode: Some(model.into()),
            call: Some(id.into()),
            ..Default::default()
        },
    );
    set(row.id, TaskStatus::InProgress);
    row.id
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

fn answer(block: &Block, text: &str, end: WorkEnd) {
    block.borrow_mut().settle_background(
        ToolResult {
            content: vec![Content::text(text)],
            details: Value::Null,
            is_error: end == WorkEnd::Failed,
        },
        end,
    );
}

#[test]
fn an_agent_is_its_task_until_it_ends() {
    let _g = lock();
    task_store().clear();
    let id = work("a1", TaskSource::Subagent, "Review cart and tax", "explore");
    let args =
        json!({"subagent_type": "explore", "description": "Review cart and tax", "prompt": "x"});
    let block = background("Agent", "a1", args);
    assert_eq!(rows(&block, 100), [" ◉ Agent Review cart and tax ▸"]);
    assert!(block.borrow().awaits_result());
    assert!(!block.borrow().is_freezable());

    advance_clock_for_tests(87_000);
    set(id, TaskStatus::Done);
    assert!(block.borrow_mut().sync_background());
    assert_eq!(
        rows(&block, 100),
        [" ● Agent Review cart and tax  done · 1m27s ▸"]
    );

    // The store drops ended rows with the next message; the row keeps its end.
    task_store().clear();
    answer(
        &block,
        "explore#1 finished ● — Fine.\n\nThe cart is right.",
        WorkEnd::Done,
    );
    let shown = rows(&block, 100);
    assert_eq!(shown, [" ● Agent Review cart and tax  done · 1m27s ▸"]);
    block.borrow_mut().set_expanded(true);
    assert!(rows(&block, 100)
        .iter()
        .any(|row| row.contains("The cart is right.")));
    assert!(block.borrow().is_freezable());
}

#[test]
fn a_failed_agent_says_why_under_its_row() {
    let _g = lock();
    task_store().clear();
    let args = json!({"subagent_type": "explore", "description": "Read the page", "prompt": "x"});
    let block = background("Agent", "a2", args);
    answer(
        &block,
        "explore#1 (\"Read the page\") failed ⊗ — OpenCode Go has gpt-5.4-pro turned off for you. 403",
        WorkEnd::Failed,
    );
    assert_eq!(
        rows(&block, 100),
        [
            " ⊗ Agent Read the page  failed ▸",
            "    OpenCode Go has gpt-5.4-pro turned off for you. 403",
            "    /model to pick another",
        ]
    );
    // A frozen row keeps the reason.
    block.borrow_mut().freeze();
    assert_eq!(rows(&block, 100).len(), 3);
}

#[test]
fn an_agent_of_an_earlier_process_reads_stopped() {
    let _g = lock();
    task_store().clear();
    let args = json!({"subagent_type": "explore", "description": "Look around", "prompt": "x"});
    let block = background("Agent", "a3", args);
    block.borrow_mut().stop_lost_background();
    assert_eq!(rows(&block, 100)[0], " ⊗ Agent Look around  stopped ▸");
}

#[test]
fn a_shell_job_is_one_row_named_after_its_program() {
    let _g = lock();
    task_store().clear();
    let key = hoocode_code_tool_bash::jobs::row_key("job-9");
    let command = "cd /repo && sh scripts/slow-suite.sh > out.log 2>&1";
    let put = |status: TaskStatus, note: Option<&str>| {
        task_store().upsert_keyed(
            &key,
            command,
            CreateTaskOptions {
                source: Some(TaskSource::Shell),
                key: Some(key.clone()),
                ..Default::default()
            },
            TaskPatch {
                status: Some(status),
                note: Some(note.map(str::to_string)),
                ..Default::default()
            },
        );
    };
    put(TaskStatus::InProgress, None);
    let block = call(
        "Shell",
        "s1",
        json!({"command": command}),
        json!({"jobId": "job-9"}),
    );
    assert_eq!(rows(&block, 100), [" ◉ Shell slow-suite.sh  background ▸"]);

    advance_clock_for_tests(14_000);
    put(TaskStatus::Failed, Some("exit 2"));
    assert!(block.borrow_mut().sync_background());
    assert_eq!(rows(&block, 60), [" ⊗ Shell slow-suite.sh  exit 2 · 14s ▸"]);
    task_store().clear();
}

#[test]
fn a_picture_says_its_model_then_its_file() {
    let _g = lock();
    task_store().clear();
    work(
        "i1",
        TaskSource::Image,
        "A wooden shop counter",
        "opencode-go/grok-4.7",
    );
    let args = json!({"prompt": "A wooden shop counter"});
    let block = background("Image", "i1", args.clone());
    assert_eq!(
        rows(&block, 100),
        [" ◉ Image A wooden shop counter  grok-4.7"]
    );
    answer(
        &block,
        "img-1 done. Saved to /repo/images/img-1.png (1024×1024, grok-4.7). Read it once to check it against the request.",
        WorkEnd::Done,
    );
    let shown = rows(&block, 100);
    assert_eq!(shown[0], " ● Image A wooden shop counter  done ▸");
    assert_eq!(shown[1], "    images/img-1.png");

    let stopped = background("Image", "i2", args.clone());
    let id = work("i2", TaskSource::Image, "A wooden shop counter", "grok-4.7");
    set(id, TaskStatus::Cancelled);
    answer(
        &stopped,
        "img-2 failed: cancelled. The provider may still have counted it.",
        WorkEnd::Failed,
    );
    assert_eq!(
        rows(&stopped, 100),
        [
            " ⊗ Image A wooden shop counter  you stopped it ▸",
            "    The provider may still have counted it.",
        ]
    );

    let failed = background("Video", "v1", json!({"prompt": "A paper bag sliding"}));
    answer(
        &failed,
        "video-1 failed: Magic Hour could not be reached. Nothing was charged. Not retried.",
        WorkEnd::Failed,
    );
    assert_eq!(
        rows(&failed, 60),
        [
            " ⊗ Video A paper bag sliding  not made ▸",
            "    Magic Hour could not be reached. Nothing was charged.",
        ]
    );
    task_store().clear();
}

#[test]
fn a_long_reason_under_a_failed_row_ends_in_dots_and_not_in_a_style_code() {
    let _g = lock();
    let why = "No login for magic-hour, which the video model magic-hour/ltx-2.5 needs. \
               Use /login for magic-hour, or pick another video model in /model.";
    for width in 40..=90 {
        let mut block = ToolExecutionComponent::new(
            "Video",
            "call-clip",
            json!({"prompt": "A paper bag"}),
            ToolExecutionOptions::default(),
            Some(registered_tool_definition("Video")),
            "/repo",
        );
        block.mark_execution_started();
        block.set_args_complete();
        block.update_result(
            ToolResult {
                content: vec![Content::text(why)],
                details: Value::Null,
                is_error: true,
            },
            false,
        );
        let shown = rows(&Rc::new(RefCell::new(block)), width);
        let last = shown.last().expect("a reason row");
        assert!(!last.contains('['), "{width}: {shown:?}");
        assert!(
            last.ends_with('…') || last.ends_with("/model."),
            "{width}: {shown:?}"
        );
    }
}
