//! Rows: an image is a task-store row while it runs, and settles when it ends.

use std::sync::Arc;

use hoocode_code_task_store::{ActionNotifier, RowAction, TaskSource, TaskStatus, TaskStore};

use crate::common::*;

fn leak_store() -> &'static TaskStore {
    Box::leak(Box::new(TaskStore::new()))
}

fn image_rows(store: &TaskStore) -> Vec<hoocode_code_task_store::Task> {
    store
        .list()
        .into_iter()
        .filter(|t| t.source == Some(TaskSource::Image))
        .collect()
}

fn notifier() -> ActionNotifier {
    Arc::new(|_| {})
}

#[test]
fn a_running_image_is_a_row_with_the_prompt_the_model_and_an_abort() {
    let store = leak_store();
    let picked = Picker::new("opencode-go", "gpt-6-luna");
    let (stream, _) = fake_stream(Reply::Hang);
    let def = hoocode_code_tool_image::create_image_tool_definition(options(
        &picked,
        stream,
        Some(store),
    ));
    let s = session();
    start(
        &def,
        &s.ctx,
        "call-1",
        create("a fox in the snow, painted in soft ink and gold leaf, very detailed"),
    )
    .expect("preflight");

    let rows = image_rows(store);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.status, TaskStatus::InProgress);
    assert_eq!(row.action, Some(RowAction::Abort));
    assert_eq!(row.subagent_mode.as_deref(), Some("opencode-go/gpt-6-luna"));
    assert!(row.title.starts_with("a fox in the snow"));
    assert!(row.title.chars().count() <= 60, "{}", row.title);
    assert!(row.key.as_deref().unwrap().ends_with(":img-1"));
    assert_eq!(row.log_path, None);
}

#[test]
fn a_finished_image_is_done_and_a_failed_one_carries_its_short_reason() {
    let store = leak_store();
    let picked = Picker::new("opencode-go", "gpt-6-luna");

    let (stream, _) = fake_stream(Reply::Image(png_bytes(18, 32)));
    let good = hoocode_code_tool_image::create_image_tool_definition(options(
        &picked,
        stream,
        Some(store),
    ));
    let s = session();
    let ok = start(&good, &s.ctx, "call-1", create("a fox")).expect("preflight");
    run(&good, &s.ctx, "call-1", &ok.canonical, None).expect("ok");

    let (stream, _) = fake_stream(Reply::Error("429 rate limit exceeded".into()));
    let bad = hoocode_code_tool_image::create_image_tool_definition(options(
        &picked,
        stream,
        Some(store),
    ));
    let failed = start(&bad, &s.ctx, "call-2", create("a fox")).expect("preflight");
    run(&bad, &s.ctx, "call-2", &failed.canonical, None).expect_err("fails");

    let rows = image_rows(store);
    assert_eq!(rows.len(), 2);
    let done = rows.iter().find(|r| r.status == TaskStatus::Done).unwrap();
    let statuses: Vec<TaskStatus> = rows.iter().map(|r| r.status).collect();
    assert!(statuses.contains(&TaskStatus::Done), "{statuses:?}");
    assert!(statuses.contains(&TaskStatus::Failed), "{statuses:?}");
    assert_eq!(done.action, None, "a settled row offers no action");
    let failed_row = rows
        .iter()
        .find(|r| r.status == TaskStatus::Failed)
        .unwrap();
    assert_eq!(failed_row.note.as_deref(), Some("quota or rate limit"));
    assert_eq!(failed_row.action, None);
}

#[test]
fn the_panel_abort_stops_a_running_image_and_the_row_is_cancelled() {
    let store = leak_store();
    let picked = Picker::new("opencode-go", "gpt-6-luna");
    let (stream, calls) = fake_stream(Reply::Hang);
    let def = hoocode_code_tool_image::create_image_tool_definition(options(
        &picked,
        stream,
        Some(store),
    ));
    let s = session();
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");

    let execute_ctx = s.ctx.clone();
    let canonical = bg.canonical.clone();
    let execute_def = def.clone();
    let worker = hoocode_runtime::spawn_thread("image-test-run", move || {
        run(&execute_def, &execute_ctx, "call-1", &canonical, None)
    });

    // Wait for the run to reach the provider, then press Abort on the row.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while calls.count() == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the run never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let row = image_rows(store).remove(0);
    store
        .perform(row.id, RowAction::Abort, notifier())
        .expect("the row can be aborted");

    let error = error_text(worker.join().expect("no panic"));
    assert_eq!(
        error,
        "img-1 failed: cancelled. The provider may still have counted it. Not retried."
    );
    assert_eq!(image_rows(store)[0].status, TaskStatus::Cancelled);
}

#[test]
fn abort_is_refused_once_the_image_is_done() {
    let store = leak_store();
    let picked = Picker::new("opencode-go", "gpt-6-luna");
    let (stream, _) = fake_stream(Reply::Image(png_bytes(18, 32)));
    let def = hoocode_code_tool_image::create_image_tool_definition(options(
        &picked,
        stream,
        Some(store),
    ));
    let s = session();
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    let row = image_rows(store).remove(0);
    // The row no longer offers Abort, so the store refuses before the handler is asked.
    let refused = store.perform(row.id, RowAction::Abort, notifier());
    assert!(refused.is_err());
}

fn row_id_of(store: &TaskStore, suffix: &str) -> u64 {
    image_rows(store)
        .into_iter()
        .find(|t| t.key.as_deref().is_some_and(|k| k.ends_with(suffix)))
        .map(|t| t.id)
        .expect("the row")
}

#[test]
fn a_repeated_call_id_has_a_row_and_an_abort_for_each_image() {
    let store = leak_store();
    let picked = Picker::new("opencode-go", "gpt-6-luna");
    let (stream, calls) = fake_stream(Reply::Image(png_bytes(18, 32)));
    let def = hoocode_code_tool_image::create_image_tool_definition(options(
        &picked,
        stream,
        Some(store),
    ));
    let s = session();
    let first = start(&def, &s.ctx, "call_0", create("one")).expect("first");
    let second = start(&def, &s.ctx, "call_0", create("two")).expect("second");
    assert_eq!(image_rows(store).len(), 2);

    store
        .perform(row_id_of(store, ":img-1"), RowAction::Abort, notifier())
        .expect("img-1 can be aborted");
    // The first run takes the oldest slot of the call, img-1, which is already aborted: it sends nothing.
    let error = error_text(run(&def, &s.ctx, "call_0", &first.canonical, None));
    assert_eq!(
        error,
        "img-1 failed: cancelled before it was sent. Nothing was generated. Not retried."
    );
    assert_eq!(calls.count(), 0);
    // img-2 is still in progress, with its own Abort, and runs to its end.
    let rows = image_rows(store);
    let left = rows
        .iter()
        .find(|t| t.key.as_deref().is_some_and(|k| k.ends_with(":img-2")))
        .expect("img-2 row");
    assert_eq!(left.status, TaskStatus::InProgress);
    assert_eq!(left.action, Some(RowAction::Abort));

    let result = run(&def, &s.ctx, "call_0", &second.canonical, None).expect("img-2 runs");
    assert!(
        text_of(&result).starts_with("img-2 done."),
        "{}",
        text_of(&result)
    );
    assert!(images_dir(&s).join("img-2.png").is_file());
    assert_eq!(calls.count(), 1);
}

#[test]
fn the_same_call_id_in_two_sessions_has_rows_and_aborts_apart() {
    let store = leak_store();
    let picked = Picker::new("opencode-go", "gpt-6-luna");
    let (stream, calls) = fake_stream(Reply::Image(png_bytes(18, 32)));
    let def = hoocode_code_tool_image::create_image_tool_definition(options(
        &picked,
        stream,
        Some(store),
    ));
    let a = session();
    let b = session();
    let in_a = start(&def, &a.ctx, "call_0", create("in a")).expect("a");
    let in_b = start(&def, &b.ctx, "call_0", create("in b")).expect("b");
    assert_eq!(image_rows(store).len(), 2);

    let row_a = image_rows(store)
        .into_iter()
        .find(|t| t.title == "in a")
        .expect("a's row")
        .id;
    store
        .perform(row_a, RowAction::Abort, notifier())
        .expect("a can be aborted");
    let error = error_text(run(&def, &a.ctx, "call_0", &in_a.canonical, None));
    assert_eq!(
        error,
        "img-1 failed: cancelled before it was sent. Nothing was generated. Not retried."
    );

    let row_b = image_rows(store)
        .into_iter()
        .find(|t| t.title == "in b")
        .expect("b's row");
    assert_eq!(row_b.status, TaskStatus::InProgress, "b is not aborted");
    assert_eq!(row_b.action, Some(RowAction::Abort));
    let result = run(&def, &b.ctx, "call_0", &in_b.canonical, None).expect("b runs");
    assert!(
        text_of(&result).starts_with("img-1 done."),
        "{}",
        text_of(&result)
    );
    assert!(images_dir(&b).join("img-1.png").is_file());
    assert_eq!(calls.count(), 1);
}
