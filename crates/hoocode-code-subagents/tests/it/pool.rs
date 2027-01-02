#![allow(clippy::disallowed_methods)] // test code: #[tokio::test] expands to a runtime builder
//! subagent-pool.test.ts, subagent-pool-protocol.test.ts,
//! subagent-pool-registry.test.ts, subagent-pool-inherited-model.test.ts and
//! the pool half of subagent-claude-agent.test.ts.
//!
//! The mock children are shell scripts (hoocode's are Node scripts); argv is
//! recorded NUL-separated.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, SystemTime};

use hoocode_code_models::ResolvedScoped;
use hoocode_code_resources::{AgentDefinition, AgentRegistry, AgentSource};
use hoocode_code_settings::ModelCategoryName;
use hoocode_code_subagents::limits::SubagentLimitSettings;
use hoocode_code_subagents::pool::*;
use serde_json::{json, Value};

const DIR: &str = hoocode_code_paths::CONFIG_DIR_NAME;

/// Keep the agent registry's user dirs out of the real home.
fn isolate_agent_dir() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("hoocode-pool-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOOCODE_CODING_AGENT_DIR", &dir);
    });
}

fn setup() -> tempfile::TempDir {
    isolate_agent_dir();
    tempfile::tempdir().unwrap()
}

/// Sets `tid` to the `--task-id` argument.
const TASK_ID: &str =
    r#"tid=unknown; prev=; for a in "$@"; do [ "$prev" = "--task-id" ] && tid=$a; prev=$a; done"#;
const DONE_LINE: &str = r#"{"type":"done","reason":"stop","message":{"role":"assistant","content":[{"type":"text","text":"completed"}]}}"#;

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

fn mock(dir: &Path, exit_code: i32, delay_ms: u64) -> PathBuf {
    let run = if exit_code == 0 {
        format!("echo '{DONE_LINE}'")
    } else {
        "echo 'mock error' >&2".to_string()
    };
    script(
        dir,
        "mock.sh",
        &format!(
            "sleep {}\necho '{{\"type\":\"start\",\"partial\":{{}}}}'\n{run}\nexit {exit_code}",
            delay_ms as f64 / 1000.0
        ),
    )
}

fn result_json(summary: &str, status: &str, confidence: f64) -> String {
    json!({"summary": summary, "files_changed": [], "confidence": confidence, "status": status})
        .to_string()
}

/// Records argv, writes a valid result.json for its task id, exits 0.
fn result_writer(dir: &Path, delay_ms: u64) -> PathBuf {
    script(
        dir,
        "mock-result.sh",
        &format!(
            "printf '%s\\0' \"$@\" > argv.bin\n{TASK_ID}\nsleep {}\nmkdir -p {DIR}/dispatch/$tid\nprintf '%s' '{}' > {DIR}/dispatch/$tid/result.json\necho '{DONE_LINE}'\nexit 0",
            delay_ms as f64 / 1000.0,
            result_json("background done", "complete", 0.9)
        ),
    )
}

fn argv_recorder(dir: &Path) -> PathBuf {
    script(
        dir,
        "mock-argv.sh",
        &format!("printf '%s\\0' \"$@\" > argv.bin\necho '{DONE_LINE}'\nexit 0"),
    )
}

fn read_argv(dir: &Path) -> Vec<String> {
    read_argv_file(&dir.join("argv.bin"))
}

fn read_argv_file(path: &Path) -> Vec<String> {
    let bytes = std::fs::read(path).unwrap();
    let mut argv: Vec<String> = bytes
        .split(|b| *b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    argv.pop();
    argv
}

fn arg_after(argv: &[String], flag: &str) -> Option<String> {
    let i = argv.iter().position(|a| a == flag)?;
    argv.get(i + 1).cloned()
}

fn write_valid_result(cwd: &Path, task_id: &str) {
    let dir = hoocode_code_paths::dispatch_task_dir(cwd, task_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("result.json"),
        json!({"summary": "All files updated successfully", "files_changed": ["src/foo.ts"], "confidence": 0.95, "status": "complete"}).to_string(),
    )
    .unwrap();
}

fn pool(exe: PathBuf, max: usize, cwd: &Path) -> SubagentPool {
    SubagentPool::new(SubagentPoolOptions {
        executable: exe,
        max_concurrency: Some(max),
        cwd: Some(cwd.to_path_buf()),
        ..Default::default()
    })
}

fn task(id: &str, agent: &str, text: &str) -> SubagentPoolTask {
    SubagentPoolTask {
        task_id: id.into(),
        agent_type: agent.into(),
        task: text.into(),
        ..Default::default()
    }
}

fn record(pool: &SubagentPool, name: &'static str) -> Arc<Mutex<Vec<Value>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    pool.on(move |event| {
        if event.name == name {
            sink.lock().unwrap().push(event.data.clone());
        }
    });
    seen
}

fn env_with(pairs: &[(&str, &str)], remove: &[&str]) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    for key in remove {
        for prefix in hoocode_code_paths::ENV_PREFIXES {
            env.remove(&format!("{prefix}{key}"));
        }
    }
    for (k, v) in pairs {
        env.insert(k.to_string(), v.to_string());
    }
    env
}

#[tokio::test]
async fn spawns_a_subagent_and_waits_for_the_result() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 0), 2, dir.path());
    write_valid_result(dir.path(), "t1");
    p.spawn(task("t1", "explore", "hello")).unwrap();
    let result = p.wait_for("t1").await.unwrap();
    assert_eq!(result.task_id, "t1");
    assert!(result.ok);
    assert_eq!(result.exit_code, Some(0));
    assert!(result.stdout.contains("completed"));
    assert_eq!(p.running_count(), 0);
    assert_eq!(p.queued_count(), 0);
    p.dispose();
}

/// With the default options the root pool runs eight tasks at once and queues
/// the ninth: the cold pool's default is the root's default.
#[tokio::test]
async fn twelve_tasks_run_concurrently_with_default_options() {
    let dir = setup();
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: mock(dir.path(), 0, 200),
        cwd: Some(dir.path().to_path_buf()),
        ..Default::default()
    });
    let ids: Vec<String> = (1..=13).map(|n| format!("c{n}")).collect();
    for id in &ids {
        write_valid_result(dir.path(), id);
        p.spawn(task(id, "explore", id)).unwrap();
    }
    assert_eq!(p.running_count(), 12);
    assert_eq!(p.queued_count(), 1);
    for id in &ids {
        p.wait_for(id).await.unwrap();
    }
    assert_eq!(p.running_count(), 0);
    p.dispose();
}

#[tokio::test]
async fn respects_max_concurrency() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 50), 2, dir.path());
    for id in ["t1", "t2", "t3"] {
        write_valid_result(dir.path(), id);
        p.spawn(task(id, "explore", id)).unwrap();
    }
    assert_eq!(p.running_count(), 2);
    assert_eq!(p.queued_count(), 1);
    for id in ["t1", "t2", "t3"] {
        p.wait_for(id).await.unwrap();
    }
    assert_eq!(p.running_count(), 0);
    assert_eq!(p.queued_count(), 0);
    p.dispose();
}

#[tokio::test]
async fn priority_ordering_explore_before_others_when_queued() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 50), 1, dir.path());
    let order = Arc::new(Mutex::new(Vec::new()));
    let sink = order.clone();
    p.on(move |event| {
        if event.name == "task_done" {
            sink.lock()
                .unwrap()
                .push(event.data["task_id"].as_str().unwrap().to_string());
        }
    });
    write_valid_result(dir.path(), "blocker");
    p.spawn(task("blocker", "edit", "block")).unwrap();
    for (id, agent) in [("t1", "doc"), ("t2", "explore"), ("t3", "edit")] {
        write_valid_result(dir.path(), id);
        p.spawn(task(id, agent, "x")).unwrap();
    }
    for id in ["blocker", "t2", "t3", "t1"] {
        p.wait_for(id).await.unwrap();
    }
    // The TS test records its own await order (always blocker, t2, t3, t1).
    // By priorityOf, explore runs first and doc/edit tie (FIFO), so the real
    // completion order is blocker, t2, t1, t3.
    assert_eq!(*order.lock().unwrap(), vec!["blocker", "t2", "t1", "t3"]);
    p.dispose();
}

#[tokio::test]
async fn emits_task_failed_after_retry_on_persistent_spawn_failure() {
    let dir = setup();
    let p = pool(dir.path().join("nonexistent-binary"), 2, dir.path());
    let failed = record(&p, "task_failed");
    p.spawn(task("t1", "explore", "hello")).unwrap();
    let result = p.wait_for("t1").await.unwrap();
    assert!(!result.ok);
    assert!(result.error.is_some());
    let failed = failed.lock().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["task_id"], "t1");
    p.dispose();
}

#[tokio::test]
async fn duplicate_task_id_is_an_error() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 0), 2, dir.path());
    write_valid_result(dir.path(), "t1");
    p.spawn(task("t1", "explore", "hello")).unwrap();
    assert_eq!(
        p.spawn(task("t1", "explore", "hello")).unwrap_err().0,
        "Duplicate task_id: t1"
    );
    p.dispose();
}

/// A queued run has no pid yet, but the pool holds it: it is live, so the
/// picker does not call it interrupted and offer its resume.
#[tokio::test]
async fn a_queued_or_running_task_is_live_until_the_pool_drops_it() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 5000), 1, dir.path());
    p.spawn(task("t1", "explore", "hello")).unwrap();
    p.spawn(task("t2", "explore", "hello")).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(p.queued_count(), 1, "t2 waits for the one slot");
    assert!(p.is_live("t1"), "running");
    assert!(p.is_live("t2"), "queued");
    assert!(!p.is_live("nope"));
    p.dispose();
    assert!(!p.is_live("t1"), "disposed");
}

#[tokio::test]
async fn dispose_kills_running_processes_and_rejects_waiters() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 5000), 2, dir.path());
    p.spawn(task("t1", "explore", "hello")).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(p.running_count(), 1);
    let waiter = {
        let p = p.clone();
        tokio::spawn(async move { p.wait_for("t1").await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    p.dispose();
    assert_eq!(
        waiter.await.unwrap().unwrap_err().0,
        "SubagentPool disposed"
    );
    assert_eq!(p.running_count(), 0);
    assert_eq!(p.queued_count(), 0);
}

#[tokio::test]
async fn tracks_slot_metadata() {
    let dir = setup();
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: mock(dir.path(), 0, 200),
        max_concurrency: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        ..Default::default()
    });
    write_valid_result(dir.path(), "t1");
    p.spawn(SubagentPoolTask {
        token_budget: Some(500),
        ..task("t1", "explore", "hello")
    })
    .unwrap();
    let slot = p.slot("t1").unwrap();
    assert_eq!(slot.agent_type, "explore");
    assert_eq!(slot.token_budget, 500);
    assert!(slot.pid > 0);
    assert!(p.wait_for("t1").await.unwrap().ok);
    p.dispose();
}

/// `output.json` is a post-mortem, not a transcript.
///
/// It used to embed the child's whole captured stdout — a 256KB tail of JSONL
/// events, so the recorded failures each wrote a 267-275KB file, most of it the
/// task prompt echoed back. Nothing reads it in code and the transcript already
/// lives in `session.jsonl`, so it carries the outcome, the cause and a stderr
/// tail instead.
#[tokio::test]
async fn output_json_is_a_summary_not_a_transcript() {
    let dir = setup();
    // A chatty child that would saturate the capture buffer.
    let p = pool(mock(dir.path(), 1, 0), 2, dir.path());
    p.spawn(task("summary", "explore", "hello")).unwrap();
    let _ = p.wait_for("summary").await;

    let path = hoocode_code_paths::dispatch_task_dir(dir.path(), "summary").join("output.json");
    let raw = std::fs::read_to_string(&path).unwrap();
    let parsed: Value = serde_json::from_str(&raw).unwrap();

    assert_eq!(parsed["task_id"], "summary");
    assert_eq!(parsed["ok"], false);
    assert!(parsed.get("status").is_some());
    assert!(parsed.get("stderr_tail").is_some());
    // The transcript is not here any more.
    assert!(
        parsed.get("stdout").is_none(),
        "stdout must not be embedded"
    );
    assert!(raw.len() < 64 * 1024, "output.json grew to {}", raw.len());
    p.dispose();
}

/// The stderr tail survives: that is where a provider error lives, and it is
/// what makes a failed dispatch diagnosable without the transcript.
#[tokio::test]
async fn output_json_keeps_the_stderr_tail() {
    let dir = setup();
    let exe = script(
        dir.path(),
        "mock-noisy-fail.sh",
        r#"echo '400 Upstream request failed: This Go model requires Global regions.' >&2; exit 1"#,
    );
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: exe,
        max_concurrency: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        ..Default::default()
    });
    p.spawn(task("noisy", "explore", "hello")).unwrap();
    assert!(!p.wait_for("noisy").await.unwrap().ok);
    let raw = std::fs::read_to_string(
        hoocode_code_paths::dispatch_task_dir(dir.path(), "noisy").join("output.json"),
    )
    .unwrap();
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    assert!(
        parsed["stderr_tail"]
            .as_str()
            .unwrap()
            .contains("requires Global regions"),
        "{raw}"
    );
    p.dispose();
}

#[tokio::test]
async fn fails_and_emits_task_failed_when_output_verification_fails() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 0), 2, dir.path());
    let failed = record(&p, "task_failed");
    p.spawn(task("bad-output", "explore", "hello")).unwrap();
    let result = p.wait_for("bad-output").await.unwrap();
    assert!(!result.ok);
    assert!(result
        .error
        .as_deref()
        .unwrap()
        .contains("result.json not found"));
    assert_eq!(result.exit_code, Some(0));
    let failed = failed.lock().unwrap();
    assert_eq!(failed.len(), 1);
    assert!(failed[0]["error"]
        .as_str()
        .unwrap()
        .contains("result.json not found"));
    // The dispatch dir stays for debugging, with output.json.
    assert!(
        hoocode_code_paths::dispatch_task_dir(dir.path(), "bad-output")
            .join("output.json")
            .exists()
    );
    p.dispose();
}

#[tokio::test]
async fn emits_task_done_and_keeps_the_dispatch_dir_on_success() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 0), 2, dir.path());
    let done = record(&p, "task_done");
    write_valid_result(dir.path(), "t1");
    let dispatch_dir = hoocode_code_paths::dispatch_task_dir(dir.path(), "t1");
    assert!(dispatch_dir.exists());
    p.spawn(task("t1", "explore", "hello")).unwrap();
    let result = p.wait_for("t1").await.unwrap();
    assert!(result.ok);
    assert_eq!(result.result_data.as_ref().unwrap()["status"], "complete");
    // Kept so the run stays resumable; pruning happens at dispatch time.
    assert!(dispatch_dir.join("result.json").exists());
    let done = done.lock().unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["task_id"], "t1");
    assert_eq!(done[0]["status"], "complete");
    assert_eq!(p.get_status("t1"), TaskStatus::Done);
    p.dispose();
}

#[tokio::test]
async fn get_status_reports_running_queued_failed_and_unknown() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 5000), 1, dir.path());
    p.spawn(task("t1", "explore", "hello")).unwrap();
    p.spawn(task("t2", "explore", "world")).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(p.get_status("t1"), TaskStatus::Running);
    assert_eq!(p.get_status("t2"), TaskStatus::Queued);
    for id in ["dispatch-0000-abc", "1", "explore-1"] {
        assert_eq!(p.get_status(id), TaskStatus::Unknown);
    }
    p.dispose();

    let dir = setup();
    let p = pool(mock(dir.path(), 1, 0), 2, dir.path());
    p.spawn(task("t1", "explore", "hello")).unwrap();
    p.wait_for("t1").await.unwrap();
    assert_eq!(p.get_status("t1"), TaskStatus::Failed);
    p.dispose();
}

#[tokio::test]
async fn surfaces_the_child_failure_reason_from_result_json() {
    let dir = setup();
    let reason = "Task failed: Anthropic usage limit reached. Please try again later.";
    let exe = script(
        dir.path(),
        "mock-failing.sh",
        &format!(
            "{TASK_ID}\nmkdir -p {DIR}/dispatch/$tid\nprintf '%s' '{}' > {DIR}/dispatch/$tid/result.json\nexit 1",
            result_json(reason, "failed", 0.5)
        ),
    );
    let p = pool(exe, 1, dir.path());
    p.spawn(task("quota", "general-purpose", "do work"))
        .unwrap();
    let result = p.wait_for("quota").await.unwrap();
    assert!(!result.ok);
    assert!(result
        .error
        .as_deref()
        .unwrap()
        .contains("usage limit reached"));
    assert_eq!(result.result_data.unwrap()["status"], "failed");
    p.dispose();
}

#[tokio::test]
async fn falls_back_to_the_stderr_tail_without_result_json() {
    let dir = setup();
    let p = pool(mock(dir.path(), 1, 0), 1, dir.path());
    p.spawn(task("stderr-only", "explore", "hello")).unwrap();
    let result = p.wait_for("stderr-only").await.unwrap();
    assert!(!result.ok);
    assert_eq!(result.error.as_deref(), Some("mock error"));
    p.dispose();
}

#[tokio::test]
async fn a_note_line_is_never_the_failure_reason() {
    let dir = setup();
    let exe = script(
        dir.path(),
        "mock-noted.sh",
        "echo 'Error: bad frobnicate input' >&2\necho 'Note: approvals are auto-approved' >&2\necho 'trailing chatter' >&2\nexit 1",
    );
    let p = pool(exe, 1, dir.path());
    p.spawn(task("noted", "explore", "hello")).unwrap();
    let result = p.wait_for("noted").await.unwrap();
    assert!(!result.ok);
    assert_eq!(result.error.as_deref(), Some("Error: bad frobnicate input"));
    p.dispose();
}

#[tokio::test]
async fn a_partial_result_settles_as_partial_and_stays_resumable() {
    let dir = setup();
    let exe = script(
        dir.path(),
        "mock-partial.sh",
        &format!(
            "{TASK_ID}\nmkdir -p {DIR}/dispatch/$tid\necho '{{}}' >> {DIR}/dispatch/$tid/session.jsonl\nprintf '%s' '{}' > {DIR}/dispatch/$tid/result.json\necho '{DONE_LINE}'\nexit 0",
            result_json("halfway there", "partial", 0.6)
        ),
    );
    let p = pool(exe, 1, dir.path());
    p.spawn(task("half", "explore", "hello")).unwrap();
    let result = p.wait_for("half").await.unwrap();
    assert!(result.ok);
    assert_eq!(result.status, Some(ResultStatus::Partial));
    assert!(hoocode_code_paths::dispatch_task_dir(dir.path(), "half")
        .join("session.jsonl")
        .exists());
    let resumed = p
        .resume("half", "keep going", DispatchOptions::default())
        .await
        .unwrap();
    assert_eq!(
        resumed.result.as_ref().and_then(|r| r.status),
        Some(ResultStatus::Partial)
    );
    p.dispose();
}

/// A dispatch dir named `name` (under the test cwd) whose mtime is `age` ago.
fn aged_dispatch_dir(cwd: &Path, name: &str, age: Duration) -> PathBuf {
    let path = hoocode_code_paths::dispatch_task_dir(cwd, name);
    std::fs::create_dir_all(&path).unwrap();
    set_age(&path, age);
    path
}

fn set_age(path: &Path, age: Duration) {
    let when = std::time::SystemTime::now() - age;
    std::fs::File::open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[test]
fn prune_keeps_the_newest_fifty_and_removes_only_old_dirs() {
    let dir = setup();
    let cwd = dir.path();
    // 60 old dirs, `dispatch-000` the newest of them.
    for i in 0..60 {
        let age = 2 * DAY + Duration::from_secs(60 * i);
        aged_dispatch_dir(cwd, &format!("dispatch-{i:03}"), age);
    }
    // A fresh dir is the newest overall, so it takes rank 0 of the 50.
    aged_dispatch_dir(cwd, "dispatch-fresh", Duration::ZERO);
    prune_dispatch_dirs(cwd, 50, DAY);
    let root = hoocode_code_paths::dispatch_root(cwd);
    assert!(root.join("dispatch-fresh").exists());
    for i in 0..49 {
        assert!(root.join(format!("dispatch-{i:03}")).exists(), "{i}");
    }
    for i in 49..60 {
        assert!(!root.join(format!("dispatch-{i:03}")).exists(), "{i}");
    }
}

#[test]
fn prune_keeps_recent_dirs_beyond_the_count_and_ignores_other_dirs() {
    let dir = setup();
    let cwd = dir.path();
    aged_dispatch_dir(cwd, "dispatch-a", Duration::ZERO);
    aged_dispatch_dir(cwd, "dispatch-b", Duration::from_secs(60 * 60));
    aged_dispatch_dir(cwd, "dispatch-c", 2 * DAY);
    aged_dispatch_dir(cwd, "dispatch-d", 2 * DAY + Duration::from_secs(60));
    aged_dispatch_dir(cwd, "not-a-dispatch", 3 * DAY);
    prune_dispatch_dirs(cwd, 1, DAY);
    let root = hoocode_code_paths::dispatch_root(cwd);
    // `b` is beyond the count but not yet a day old; `c` and `d` are both.
    assert!(root.join("dispatch-a").exists());
    assert!(root.join("dispatch-b").exists());
    assert!(!root.join("dispatch-c").exists());
    assert!(!root.join("dispatch-d").exists());
    assert!(root.join("not-a-dispatch").exists());
}

#[test]
fn prune_spares_an_old_dir_whose_session_is_still_being_written() {
    let dir = setup();
    let cwd = dir.path();
    aged_dispatch_dir(cwd, "dispatch-now", Duration::ZERO);
    // A resumed run appends to an old session: the file is fresh, the dir is not.
    let resumed = aged_dispatch_dir(cwd, "dispatch-resumed", 3 * DAY);
    let session = resumed.join("session.jsonl");
    std::fs::write(&session, "{\"type\":\"message\"}\n").unwrap();
    set_age(&resumed, 3 * DAY);
    aged_dispatch_dir(cwd, "dispatch-idle", 3 * DAY);
    prune_dispatch_dirs(cwd, 1, DAY);
    let root = hoocode_code_paths::dispatch_root(cwd);
    assert!(root.join("dispatch-now").exists());
    assert!(resumed.exists(), "a session being written must survive");
    assert!(!root.join("dispatch-idle").exists());
}

/// Resuming a session makes it the newest thing on disk. A prune that runs
/// straight after cannot take it, even though it was written days ago and the
/// prune keeps nothing by count.
#[tokio::test]
async fn resume_keeps_the_session_it_continues_from_being_pruned() {
    let dir = setup();
    let cwd = dir.path();
    let p = pool(result_writer(cwd, 0), 1, cwd);
    // `pool()` queues a startup sweep of old dispatch dirs on the single bg
    // thread. Let it finish first, or it can delete the aged dirs made below.
    hoocode_runtime::spawn_bg(async {}).await.unwrap();
    let original = aged_dispatch_dir(cwd, "dispatch-orig", 3 * DAY);
    let session = original.join("session.jsonl");
    std::fs::write(&session, "{\"type\":\"session\"}\n").unwrap();
    std::fs::write(
        original.join("dispatch-log.json"),
        r#"{"agent_type":"explore"}"#,
    )
    .unwrap();
    set_age(&session, 3 * DAY);
    set_age(&original, 3 * DAY);
    aged_dispatch_dir(cwd, "dispatch-idle", 3 * DAY);
    p.resume("dispatch-orig", "follow-up", DispatchOptions::default())
        .await
        .unwrap();
    let modified = std::fs::metadata(&original).unwrap().modified().unwrap();
    assert!(
        SystemTime::now().duration_since(modified).unwrap() < Duration::from_secs(60),
        "resume should touch the dispatch dir"
    );
    prune_dispatch_dirs(cwd, 0, DAY);
    assert!(original.exists(), "the session being resumed must survive");
    assert!(!hoocode_code_paths::dispatch_task_dir(cwd, "dispatch-idle").exists());
    p.dispose();
}

/// A dir whose task the pool is running or has queued is never removed, even
/// when it is old and beyond the keep count.
#[test]
fn prune_never_removes_a_dir_whose_task_is_live() {
    let dir = setup();
    let cwd = dir.path();
    aged_dispatch_dir(cwd, "dispatch-running", 3 * DAY);
    aged_dispatch_dir(cwd, "dispatch-finished", 3 * DAY);
    let live = HashSet::from(["dispatch-running".to_string()]);
    prune_dispatch_dirs_keeping(cwd, 0, DAY, &live);
    let root = hoocode_code_paths::dispatch_root(cwd);
    assert!(root.join("dispatch-running").exists());
    assert!(!root.join("dispatch-finished").exists());
}

#[tokio::test]
async fn passes_a_default_max_turns_cap_and_a_persisted_session() {
    let dir = setup();
    let p = pool(argv_recorder(dir.path()), 1, dir.path());
    write_valid_result(dir.path(), "mt-task");
    p.spawn(task("mt-task", "explore", "scan")).unwrap();
    p.wait_for("mt-task").await.unwrap();
    let argv = read_argv(dir.path());
    assert_eq!(
        arg_after(&argv, "--max-turns"),
        Some(DEFAULT_SUBAGENT_MAX_TURNS.to_string())
    );
    assert_eq!(
        arg_after(&argv, "--session").map(PathBuf::from),
        Some(hoocode_code_paths::dispatch_task_dir(dir.path(), "mt-task").join("session.jsonl"))
    );
    assert!(!argv.contains(&"--no-session".to_string()));
    assert_eq!(&argv[..2], ["--mode", "json"]);
    assert_eq!(argv.last().map(String::as_str), Some("Task: scan"));
    p.dispose();
}

/// The child is told the same deadline the lifeguard enforces, so it can ask to
/// wrap up and write a result before the parent kills it. 2026-10-10: every
/// agent type gets the same deadline (4 hours by default since 2026-10-16).
///
/// Without this the parent SIGKILLs at the deadline and `result.json` — only
/// written after `prompt()` returns — never appears, so every finished turn is
/// lost. Four of the ten recorded runs died that way holding 4-11 turns each.
#[tokio::test]
async fn passes_the_deadline_so_the_child_can_wrap_up() {
    let one_hour_ms = 60 * 60 * 1000;
    for (agent, expected_ms) in [
        ("code-review", one_hour_ms),
        ("general-purpose", one_hour_ms),
        ("explore", one_hour_ms),
    ] {
        let dir = setup();
        let p = pool(argv_recorder(dir.path()), 1, dir.path());
        let id = format!("deadline-{agent}");
        write_valid_result(dir.path(), &id);
        p.spawn(task(&id, agent, "scan")).unwrap();
        p.wait_for(&id).await.unwrap();
        let argv = read_argv(dir.path());
        assert_eq!(
            arg_after(&argv, "--deadline-ms"),
            Some(expected_ms.to_string()),
            "agent {agent}"
        );
        // The base is sent, never the load-scaled budget: under load the parent
        // widens its kill, so the child's wrap-up lands first either way.
        let deadline = argv.iter().position(|a| a == "--deadline-ms").unwrap() + 1;
        assert!(
            !argv
                .iter()
                .enumerate()
                .any(|(i, a)| i == deadline && a.parse::<u64>().is_ok_and(|v| v > expected_ms)),
            "deadline must not exceed the lifeguard's base for {agent}"
        );
        p.dispose();
    }
}

#[tokio::test]
async fn passes_a_token_limit_of_twice_the_budget() {
    for (agent, expected) in [("explore", 300_000u64), ("general-purpose", 600_000)] {
        let dir = setup();
        let p = pool(argv_recorder(dir.path()), 1, dir.path());
        let id = format!("tokens-{agent}");
        write_valid_result(dir.path(), &id);
        p.spawn(task(&id, agent, "scan")).unwrap();
        p.wait_for(&id).await.unwrap();
        let argv = read_argv(dir.path());
        assert_eq!(
            arg_after(&argv, "--token-limit"),
            Some(expected.to_string()),
            "agent {agent}"
        );
        p.dispose();
    }
}

fn env_capture(dir: &Path) -> PathBuf {
    script(
        dir,
        "mock-env.sh",
        &format!(
            "printf '%s %s' \"${{HOOCODE_SUBAGENT_DEPTH-null}}\" \"${{HOOCODE_SUBAGENT_MAX_DEPTH-null}}\" > env.txt\necho '{DONE_LINE}'"
        ),
    )
}

#[tokio::test]
async fn stamps_depth_1_on_a_child_and_propagates_the_cap() {
    let dir = setup();
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: env_capture(dir.path()),
        max_concurrency: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        env: Some(env_with(
            &[("HOOCODE_SUBAGENT_MAX_DEPTH", "2")],
            &["SUBAGENT_DEPTH", "SUBAGENT_MAX_DEPTH"],
        )),
        ..Default::default()
    });
    write_valid_result(dir.path(), "d-root");
    p.spawn(task("d-root", "explore", "scan")).unwrap();
    p.wait_for("d-root").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("env.txt")).unwrap(),
        "1 2"
    );
    p.dispose();
}

#[tokio::test]
async fn increments_depth_across_nesting_levels() {
    let dir = setup();
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: env_capture(dir.path()),
        max_concurrency: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        env: Some(env_with(
            &[
                ("HOOCODE_SUBAGENT_DEPTH", "1"),
                ("HOOCODE_SUBAGENT_MAX_DEPTH", "2"),
            ],
            &["SUBAGENT_DEPTH", "SUBAGENT_MAX_DEPTH"],
        )),
        ..Default::default()
    });
    write_valid_result(dir.path(), "d-nested");
    p.spawn(task("d-nested", "explore", "scan")).unwrap();
    p.wait_for("d-nested").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("env.txt")).unwrap(),
        "2 2"
    );
    p.dispose();
}

fn write_project_agent(cwd: &Path, name: &str, content: &str) {
    let dir = cwd.join(DIR).join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.md")), content).unwrap();
}

const ORCHESTRATOR: &str = "---\nname: orchestrator\ndescription: Breaks work into subtasks and delegates each.\ntools: Read, Shell\ndelegate: true\n---\nDelegate subtasks via the Agent tool.\n";

async fn run_with_cap(cwd: &Path, agent: &str, max_depth: &str) -> Vec<String> {
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: argv_recorder(cwd),
        max_concurrency: Some(1),
        cwd: Some(cwd.to_path_buf()),
        env: Some(env_with(
            &[("HOOCODE_SUBAGENT_MAX_DEPTH", max_depth)],
            &["SUBAGENT_DEPTH", "SUBAGENT_MAX_DEPTH"],
        )),
        ..Default::default()
    });
    write_valid_result(cwd, "a-task");
    p.spawn(task("a-task", agent, "do a multi-part job"))
        .unwrap();
    p.wait_for("a-task").await.unwrap();
    p.dispose();
    read_argv(cwd)
}

#[tokio::test]
async fn a_delegate_agent_gets_task_tools_when_nesting_is_permitted() {
    let dir = setup();
    write_project_agent(dir.path(), "orchestrator", ORCHESTRATOR);
    let argv = run_with_cap(dir.path(), "orchestrator", "2").await;
    assert!(argv.contains(&"--enable-subagents".to_string()));
    let tools = arg_after(&argv, "--tools").unwrap();
    assert_eq!(tools, "Read,Shell,Agent,AgentOutput");
}

#[tokio::test]
async fn a_delegate_agent_gets_no_task_tools_at_the_default_cap() {
    let dir = setup();
    write_project_agent(dir.path(), "orchestrator", ORCHESTRATOR);
    let argv = run_with_cap(dir.path(), "orchestrator", "1").await;
    assert!(!argv.contains(&"--enable-subagents".to_string()));
    assert_eq!(arg_after(&argv, "--tools").unwrap(), "Read,Shell");
}

#[tokio::test]
async fn forwards_a_scoped_delegate_list_as_delegate_allow() {
    let dir = setup();
    write_project_agent(
        dir.path(),
        "scoped",
        "---\nname: scoped\ndescription: delegates only to explore.\ntools: Read, CodeSearch\ndelegate: explore\n---\nbody",
    );
    let argv = run_with_cap(dir.path(), "scoped", "2").await;
    assert!(argv.contains(&"--enable-subagents".to_string()));
    assert_eq!(
        arg_after(&argv, "--delegate-allow").as_deref(),
        Some("explore")
    );
}

#[tokio::test]
async fn forwards_an_agents_disallowed_tools() {
    let dir = setup();
    write_project_agent(
        dir.path(),
        "limited",
        "---\nname: limited\ndescription: restricted agent.\ntools: Read, Edit, Shell\ndisallowedTools: Shell\n---\nbody",
    );
    let argv = run_with_cap(dir.path(), "limited", "1").await;
    let denied = arg_after(&argv, "--disallowed-tools").unwrap_or_default();
    let denied: Vec<&str> = denied.split(',').collect();
    assert!(denied.contains(&"Shell"), "{denied:?}");
    // Every child is denied the plugin tools, whatever its definition says.
    for name in hoocode_code_subagents::pool::PLUGIN_TOOL_NAMES {
        assert!(denied.contains(&name), "{name} missing: {denied:?}");
    }
}

#[tokio::test]
async fn dispatch_detached_returns_a_handle_and_the_result_is_collectable() {
    let dir = setup();
    let p = pool(result_writer(dir.path(), 150), 1, dir.path());
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let tx = Mutex::new(Some(tx));
    p.on(move |event| {
        if event.name == "task_done" {
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send(event.data["task_id"].as_str().unwrap().to_string());
            }
        }
    });
    let dispatched = p
        .dispatch_detached(
            "do background work",
            DispatchOptions {
                force_agent: Some("explore".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!dispatched.handled_inline);
    let id = dispatched.task_id.unwrap();
    assert!(id.starts_with("dispatch-"));
    assert!(matches!(
        p.get_status(&id),
        TaskStatus::Running | TaskStatus::Queued
    ));
    assert!(p.collect(&id).is_none());
    assert_eq!(rx.await.unwrap(), id);
    let result = p.collect(&id).unwrap();
    assert!(result.ok);
    assert_eq!(result.result_data.unwrap()["summary"], "background done");
    assert!(p.collect(&id).is_some());
    assert_eq!(p.get_status(&id), TaskStatus::Done);
    p.dispose();
}

#[tokio::test]
async fn resume_continues_the_original_session_file() {
    let dir = setup();
    let p = pool(result_writer(dir.path(), 0), 1, dir.path());
    let original = hoocode_code_paths::dispatch_task_dir(dir.path(), "orig-task");
    std::fs::create_dir_all(&original).unwrap();
    let session = original.join("session.jsonl");
    std::fs::write(&session, "{\"type\":\"session\"}\n").unwrap();
    std::fs::write(
        original.join("dispatch-log.json"),
        r#"{"agent_type":"explore"}"#,
    )
    .unwrap();
    let resumed = p
        .resume(
            "orig-task",
            "follow-up instruction",
            DispatchOptions::default(),
        )
        .await
        .unwrap();
    assert!(!resumed.handled_inline);
    assert_eq!(resumed.agent_type.as_deref(), Some("explore"));
    let argv = read_argv(dir.path());
    assert_eq!(
        arg_after(&argv, "--session").map(PathBuf::from),
        Some(session)
    );
    assert_ne!(arg_after(&argv, "--task-id").as_deref(), Some("orig-task"));
    p.dispose();
}

#[tokio::test]
async fn resume_rejects_without_a_persisted_session() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 0), 1, dir.path());
    let err = p
        .resume("missing", "go", DispatchOptions::default())
        .await
        .unwrap_err();
    assert!(err.0.starts_with("No resumable session"), "{err}");
    p.dispose();
}

#[tokio::test]
async fn an_exceeded_token_budget_is_advisory() {
    let dir = setup();
    let exe = script(
        dir.path(),
        "mock-buster.sh",
        r#"echo '{"type":"message_end","message":{"role":"assistant","usage":{"input":0,"output":1000,"cacheRead":0,"cacheWrite":0,"totalTokens":1000}}}'"#,
    );
    let p = pool(exe, 1, dir.path());
    let exceeded = record(&p, "budget_exceeded");
    write_valid_result(dir.path(), "budget-task");
    p.spawn(SubagentPoolTask {
        token_budget: Some(500),
        ..task("budget-task", "explore", "big task")
    })
    .unwrap();
    let result = p.wait_for("budget-task").await.unwrap();
    assert!(result.ok);
    assert_eq!(result.status, Some(ResultStatus::Complete));
    assert_eq!(result.budget_exceeded, Some(true));
    assert_eq!(result.error, None);
    let exceeded = exceeded.lock().unwrap();
    assert_eq!(exceeded.len(), 1);
    assert_eq!(exceeded[0]["task_id"], "budget-task");
    assert_eq!(exceeded[0]["limit"], 500);
    p.dispose();
}

fn inject_stall(p: &SubagentPool, task_id: &str) {
    p.lifeguard().inject_event_for_testing(
        hoocode_code_subagents::lifeguard::LifeguardEvent::Stalled {
            task_id: task_id.into(),
            pid: 0,
        },
    );
}

#[tokio::test]
async fn a_late_stall_does_not_clobber_a_clean_completion() {
    let dir = setup();
    let p = pool(result_writer(dir.path(), 150), 1, dir.path());
    p.spawn(task("race", "explore", "work")).unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    inject_stall(&p, "race");
    let result = p.wait_for("race").await.unwrap();
    assert!(result.ok);
    assert_eq!(result.status, Some(ResultStatus::Complete));
    assert_eq!(result.result_data.unwrap()["summary"], "background done");
    assert_eq!(p.get_status("race"), TaskStatus::Done);
    assert!(hoocode_code_paths::dispatch_task_dir(dir.path(), "race").exists());
    p.dispose();
}

#[tokio::test]
async fn a_genuine_stall_reports_stalled() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 150), 1, dir.path());
    let stalled = record(&p, "task_stalled");
    p.spawn(task("hung", "explore", "work")).unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    inject_stall(&p, "hung");
    let result = p.wait_for("hung").await.unwrap();
    assert!(!result.ok);
    assert_eq!(result.status, Some(ResultStatus::Stalled));
    assert_eq!(p.get_status("hung"), TaskStatus::Stalled);
    assert!(stalled
        .lock()
        .unwrap()
        .iter()
        .any(|e| e["task_id"] == "hung"));
    p.dispose();
}

#[tokio::test]
async fn cancel_settles_queued_and_running_tasks() {
    let dir = setup();
    let p = pool(mock(dir.path(), 0, 5000), 1, dir.path());
    let cancelled = record(&p, "task_cancelled");
    p.spawn(task("run", "explore", "a")).unwrap();
    p.spawn(task("wait", "explore", "b")).unwrap();
    assert!(p.cancel("wait"));
    let queued = p.wait_for("wait").await.unwrap();
    assert_eq!(queued.status, Some(ResultStatus::Cancelled));
    assert_eq!(queued.error.as_deref(), Some("cancelled before start"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(p.cancel("run"));
    let running = p.wait_for("run").await.unwrap();
    assert_eq!(running.status, Some(ResultStatus::Cancelled));
    assert_eq!(p.get_status("run"), TaskStatus::Cancelled);
    assert_eq!(cancelled.lock().unwrap().len(), 2);
    assert!(!p.cancel("nope"));
    p.dispose();
}

// subagent-pool-protocol.test.ts

fn protocol_mock(dir: &Path) -> PathBuf {
    let result = json!({
        "summary": "child-written summary", "files_changed": ["src/changed.ts"],
        "confidence": 0.9, "status": "complete",
        "usage": {"input": 100, "output": 20, "cacheRead": 0, "cacheWrite": 0, "cost": 0.001},
    });
    script(
        dir,
        "mock-protocol.sh",
        &format!(
            "{TASK_ID}\necho '{{\"ping\":true}}'\necho '{DONE_LINE}'\nmkdir -p {DIR}/dispatch/$tid\nprintf '%s' '{result}' > {DIR}/dispatch/$tid/result.json\nexit 0"
        ),
    )
}

#[tokio::test]
async fn reads_the_child_written_result_json() {
    let dir = setup();
    let p = pool(protocol_mock(dir.path()), 1, dir.path());
    p.spawn(task("proto-1", "explore", "hello")).unwrap();
    let result = p.wait_for("proto-1").await.unwrap();
    assert!(result.ok);
    assert_eq!(result.status, Some(ResultStatus::Complete));
    let data = result.result_data.unwrap();
    assert_eq!(data["summary"], "child-written summary");
    assert_eq!(data["files_changed"], json!(["src/changed.ts"]));
    p.dispose();
}

#[tokio::test]
async fn dispatch_surfaces_the_child_summary_and_usage() {
    let dir = setup();
    let p = pool(protocol_mock(dir.path()), 1, dir.path());
    let result = p
        .dispatch(
            "investigate the parser thoroughly",
            DispatchOptions {
                force_agent: Some("explore".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!result.handled_inline);
    let sub = result.result.unwrap();
    assert!(sub.ok);
    let data = sub.result_data.unwrap();
    assert_eq!(data["summary"], "child-written summary");
    assert_eq!(data["usage"]["input"], 100);
    p.dispose();
}

/// T3.1: the parent forwards every event the child writes (the child keeps
/// only the types in the shared set, so an unknown type is dropped there, and
/// here `message_update` is forwarded as the coalesced text delta it is).
#[tokio::test]
async fn forwards_every_child_event_as_progress() {
    let dir = setup();
    let exe = script(
        dir.path(),
        "mock-progress.sh",
        r#"echo '{"type":"turn_end"}'
echo '{"type":"message_update"}'
echo '{"type":"tool_execution_start","toolName":"Read"}'
echo '{"type":"tool_execution_update"}'"#,
    );
    let p = pool(exe, 1, dir.path());
    let progress = record(&p, "task_progress");
    write_valid_result(dir.path(), "prog");
    p.spawn(task("prog", "explore", "x")).unwrap();
    p.wait_for("prog").await.unwrap();
    let progress = progress.lock().unwrap();
    assert_eq!(
        progress
            .iter()
            .map(|e| e["event"]["type"].clone())
            .collect::<Vec<_>>(),
        vec![
            json!("turn_end"),
            json!("message_update"),
            json!("tool_execution_start")
        ]
    );
    assert_eq!(progress[0]["agent_type"], "explore");
    p.dispose();
}

// subagent-pool-registry.test.ts / subagent-claude-agent.test.ts

fn argv_and_result_recorder(dir: &Path) -> PathBuf {
    script(
        dir,
        "mock-argv-result.sh",
        &format!(
            "printf '%s\\0' \"$@\" > argv.bin\n{TASK_ID}\nmkdir -p {DIR}/dispatch/$tid\nprintf '%s' '{}' > {DIR}/dispatch/$tid/result.json\necho '{DONE_LINE}'",
            result_json("audit complete", "complete", 0.95)
        ),
    )
}

async fn dispatch_forced(
    p: &SubagentPool,
    agent: &str,
    text: &str,
    model: Option<&str>,
) -> TaskResult {
    p.dispatch(
        text,
        DispatchOptions {
            force_agent: Some(agent.into()),
            model: model.map(String::from),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_project_agent_overrides_the_builtin_prompt_tools_and_model() {
    let dir = setup();
    write_project_agent(
        dir.path(),
        "explore",
        "---\nname: explore\ndescription: Project explore agent for testing.\ntools: Read, Glob\nmodel: pinned-model\n---\nPROJECT EXPLORE PROMPT",
    );
    let p = pool(argv_and_result_recorder(dir.path()), 5, dir.path());
    let result = dispatch_forced(&p, "explore", "investigate the module", None).await;
    assert!(result.result.unwrap().ok);
    let argv = read_argv(dir.path());
    assert_eq!(
        arg_after(&argv, "--system-prompt").as_deref(),
        Some("PROJECT EXPLORE PROMPT")
    );
    assert_eq!(
        arg_after(&argv, "--tools").as_deref(),
        Some("Read,Shell:read-only")
    );
    assert_eq!(arg_after(&argv, "--model").as_deref(), Some("pinned-model"));
    p.dispose();
}

#[tokio::test]
async fn uses_the_builtin_agents_frontmatter_tool_allowlist() {
    let dir = setup();
    let p = pool(argv_and_result_recorder(dir.path()), 5, dir.path());
    dispatch_forced(&p, "explore", "run a read-only scan", None).await;
    let argv = read_argv(dir.path());
    assert_eq!(
        arg_after(&argv, "--tools").as_deref(),
        Some("Read,Shell:read-only")
    );
    p.dispose();
}

#[tokio::test]
async fn spawns_a_claude_format_agent_with_its_prompt_tools_and_model() {
    let dir = setup();
    let agents = dir.path().join(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("security-reviewer.md"),
        "---\nname: security-reviewer\ndescription: Use to audit code for injection, auth, and secret-handling flaws.\ntools: Read, Grep, Glob, Bash\nmodel: sonnet\n---\nYou are a security reviewer. Audit the given code for vulnerabilities and report findings ordered by severity.\n",
    )
    .unwrap();
    let p = pool(argv_and_result_recorder(dir.path()), 5, dir.path());
    let result = dispatch_forced(
        &p,
        "security-reviewer",
        "Audit src/login.ts for SQL injection",
        None,
    )
    .await;
    let sub = result.result.unwrap();
    assert!(sub.ok);
    assert_eq!(sub.result_data.unwrap()["summary"], "audit complete");
    let argv = read_argv(dir.path());
    assert!(arg_after(&argv, "--system-prompt")
        .unwrap()
        .contains("You are a security reviewer."));
    assert_eq!(arg_after(&argv, "--tools").as_deref(), Some("Read,Shell"));
    assert_eq!(arg_after(&argv, "--model").as_deref(), Some("sonnet"));
    p.dispose();
}

/// Rejects every model but `parent-model`; records each run's argv.
fn model_fallback_recorder(dir: &Path) -> PathBuf {
    script(
        dir,
        "mock-fallback.sh",
        &format!(
            r#"n=$(ls argv-*.bin 2>/dev/null | wc -l | tr -d ' ')
printf '%s\0' "$@" > argv-$n.bin
model=; prev=; for a in "$@"; do [ "$prev" = "--model" ] && model=$a; prev=$a; done
case "$model" in *parent-model) ;; *) echo "No API key found for preferred model" >&2; exit 1;; esac
{TASK_ID}
mkdir -p {DIR}/dispatch/$tid
printf '%s' '{}' > {DIR}/dispatch/$tid/result.json
echo '{DONE_LINE}'"#,
            result_json("ok", "complete", 0.9)
        ),
    )
}

/// A scoped model for a pool's `scope` option.
fn scoped_model(provider: &str, id: &str, category: Option<ModelCategoryName>) -> ResolvedScoped {
    ResolvedScoped {
        model: serde_json::from_value(json!({
            "id": id, "name": id, "api": "openai-completions", "provider": provider,
            "baseUrl": "http://x", "contextWindow": 128000, "maxTokens": 100,
        }))
        .unwrap(),
        alias: None,
        category,
        effort: None,
    }
}

async fn fallback_run(provider: Option<&str>) {
    let dir = setup();
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: model_fallback_recorder(dir.path()),
        cwd: Some(dir.path().to_path_buf()),
        // `preferred-model` is the fast tier (the explore agent pins it); the
        // parent is scoped too, so the fallback can run on it.
        scope: vec![
            scoped_model("p", "preferred-model", Some(ModelCategoryName::Fast)),
            scoped_model("p", "parent-model", None),
        ],
        ..Default::default()
    });
    let result = p
        .dispatch(
            "run a read-only scan",
            DispatchOptions {
                force_agent: Some("explore".into()),
                // The concrete model the fallback runs on. `model` alone cannot
                // serve: the caller may have passed a model category
                // there instead, which would resolve to the model that failed.
                inherited_model: Some("p/parent-model".into()),
                provider: provider.map(String::from),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let sub = result.result.unwrap();
    assert!(sub.ok);
    assert_eq!(sub.used_inherited_model_fallback, Some(true));
    let first = read_argv_file(&dir.path().join("argv-0.bin"));
    let second = read_argv_file(&dir.path().join("argv-1.bin"));
    assert!(!dir.path().join("argv-2.bin").exists());
    assert_eq!(
        arg_after(&first, "--model").as_deref(),
        Some("p/preferred-model")
    );
    assert_eq!(
        arg_after(&second, "--model").as_deref(),
        Some("p/parent-model")
    );
    p.dispose();
}

#[tokio::test]
async fn retries_builtin_agents_with_the_inherited_model() {
    fallback_run(Some("parent-provider")).await;
}

#[tokio::test]
async fn falls_back_to_the_inherited_model_without_a_provider() {
    fallback_run(None).await;
}

// subagent-pool-inherited-model.test.ts

fn failed(error: &str) -> SubagentResult {
    SubagentResult {
        task_id: "t1".into(),
        exit_code: Some(1),
        status: Some(ResultStatus::Failed),
        error: Some(error.into()),
        ..Default::default()
    }
}

#[test]
fn fallback_error_matches_not_supported_and_unsupported_wording() {
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "400 The requested model is not supported"
    )));
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "model is unsupported by this provider"
    )));
    assert!(!SubagentPool::is_inherited_model_fallback_error(&failed(
        "syntax error in tool output"
    )));
}

/// Region rejections reach the parent as provider text, and hoocode's pattern
/// matched none of them — so every subagent dispatched to a gateway model the
/// account could not reach died with no retry, even though the parent's own
/// model was known-good.
#[test]
fn fallback_error_matches_region_rejections() {
    // Verbatim from the recorded failures in hoobot/.hoocode/dispatch.
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "400 Upstream request failed: This Go model requires Global regions."
    )));
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "model is not available in your region"
    )));
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "unsupported_regions: [eu]"
    )));
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "region restricted"
    )));
    // OpenCode, seen live on 2027-01-02: the workspace has the model switched off.
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "Task failed: 403 Model access is disabled for gpt-5.4-mini in this workspace."
    )));
}

/// A provider that failed the turn without saying why. This killed the one
/// recorded run that reached completion.
#[test]
fn fallback_error_matches_an_unexplained_provider_failure() {
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "Task failed: Provider finish_reason: error"
    )));
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "finishReason: error"
    )));
    assert!(SubagentPool::is_inherited_model_fallback_error(&failed(
        "Upstream request failed"
    )));
}

/// The new alternatives must not swallow ordinary task failures, or every
/// failure would be retried on the parent's model forever.
#[test]
fn fallback_error_still_ignores_unrelated_failures() {
    for error in [
        "syntax error in tool output",
        "Task failed: the model refused to continue",
        "read /tmp/x: no such file or directory",
        "error: region of interest is empty",
    ] {
        assert!(
            !SubagentPool::is_inherited_model_fallback_error(&failed(error)),
            "should not fall back on: {error}"
        );
    }
}

/// A kill reason is not itself evidence the model was at fault, so a stalled or
/// timed-out run only retries when the classifier finds a provider error in
/// what the child captured.
#[test]
fn a_kill_reason_alone_is_not_a_provider_failure() {
    let stalled = SubagentResult {
        task_id: "t1".into(),
        status: Some(ResultStatus::Stalled),
        error: Some("Subagent stalled: no output within the stall threshold.".into()),
        ..Default::default()
    };
    assert!(!SubagentPool::is_inherited_model_fallback_error(&stalled));

    // ...but the child's stderr still counts.
    let with_provider_error = SubagentResult {
        stderr: "400 Upstream request failed: This Go model requires Global regions.".into(),
        ..stalled
    };
    assert!(SubagentPool::is_inherited_model_fallback_error(
        &with_provider_error
    ));
}

fn agent(source: AgentSource, model: &str) -> AgentDefinition {
    AgentDefinition {
        name: "custom".into(),
        description: "A project agent".into(),
        tools: None,
        disallowed_tools: None,
        model: Some(model.into()),
        prompt: "do work".into(),
        source,
        file_path: None,
        max_turns: None,
        token_budget: None,
        background: None,
        delegate: None,
        delegate_to: None,
        fork: None,
    }
}

#[tokio::test]
async fn should_retry_with_inherited_model_rules() {
    let t = SubagentPoolTask {
        model: Some("claude-opus-4-7".into()),
        inherited_model: Some("claude-opus-4-7".into()),
        ..task("t1", "custom", "do work")
    };
    let result = failed("400 The requested model is not supported");
    let check = |def: AgentDefinition, task: &SubagentPoolTask| {
        let p = SubagentPool::new(SubagentPoolOptions {
            executable: "true".into(),
            ..Default::default()
        });
        let mut registry = AgentRegistry::new();
        registry.register(def);
        p.set_registry(registry);
        let answer = p.should_retry_with_inherited_model(task, &result);
        p.dispose();
        answer
    };
    assert!(check(agent(AgentSource::Project, "claude-haiku-4-5"), &t));
    assert!(check(agent(AgentSource::Builtin, "claude-haiku-4-5"), &t));
    assert!(!check(agent(AgentSource::User, "claude-haiku-4-5"), &t));
    assert!(!check(agent(AgentSource::Project, "inherit"), &t));
    let no_parent = SubagentPoolTask {
        model: None,
        inherited_model: None,
        ..t.clone()
    };
    assert!(!check(
        agent(AgentSource::Project, "claude-haiku-4-5"),
        &no_parent
    ));
    // A model tier in `model` is not a fallback target: it resolves to the
    // model that just failed, so retrying on it changes nothing.
    let tier_only = SubagentPoolTask {
        model: Some("fast".into()),
        inherited_model: None,
        ..t.clone()
    };
    assert!(!check(
        agent(AgentSource::Project, "claude-haiku-4-5"),
        &tier_only
    ));
    // ...but the same task with the parent's concrete model does fall back.
    let with_parent = SubagentPoolTask {
        model: Some("fast".into()),
        inherited_model: Some("claude-opus-4-7".into()),
        ..t
    };
    assert!(check(
        agent(AgentSource::Project, "claude-haiku-4-5"),
        &with_parent
    ));
}

/// A parent session file named like a real one (`<ts>_<id>.jsonl`), with its
/// header, so `session_id_of_file` can read the id back.
fn parent_session(cwd: &Path, id: &str) -> PathBuf {
    let sessions = cwd.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let file = sessions.join(format!("2026-10-14T00-00-00-000Z_{id}.jsonl"));
    let header = json!({
        "type": "session",
        "version": 3,
        "id": id,
        "timestamp": "2026-10-14T00:00:00.000Z",
        "cwd": cwd.to_string_lossy(),
    });
    std::fs::write(&file, format!("{header}\n")).unwrap();
    file
}

/// A child dispatched from a session writes its transcript under that
/// session's `subagents/`, and is told the session is its parent.
#[tokio::test]
async fn a_child_writes_its_transcript_under_the_parents_subagents_dir() {
    let dir = setup();
    let parent = parent_session(dir.path(), "parent-abc");
    let p = pool(argv_recorder(dir.path()), 1, dir.path());
    write_valid_result(dir.path(), "child-1");
    let mut t = task("child-1", "explore", "scan");
    t.parent_session_file = Some(parent.clone());
    p.spawn(t).unwrap();
    p.wait_for("child-1").await.unwrap();
    let argv = read_argv(dir.path());
    let expected = hoocode_code_session::subagents_dir(&parent).join("child-1.jsonl");
    assert_eq!(
        arg_after(&argv, "--session").map(PathBuf::from),
        Some(expected)
    );
    assert_eq!(
        arg_after(&argv, "--parent-session").map(PathBuf::from),
        Some(parent)
    );
    // The dispatch dir keeps the result, not the transcript.
    assert!(
        !hoocode_code_paths::dispatch_task_dir(dir.path(), "child-1")
            .join("session.jsonl")
            .exists()
    );
    p.dispose();
}

/// The dispatch log and the ledger both name the dispatching session by id.
#[tokio::test]
async fn the_dispatch_log_and_the_ledger_name_the_parent_session() {
    let dir = setup();
    let parent = parent_session(dir.path(), "parent-log");
    let p = pool(argv_and_result_recorder(dir.path()), 1, dir.path());
    let dispatched = p
        .dispatch(
            "audit the module",
            DispatchOptions {
                force_agent: Some("explore".into()),
                task_id: Some("logged-1".into()),
                parent_session_file: Some(parent),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(dispatched.result.is_some_and(|r| r.ok));
    let log: Value = serde_json::from_str(
        &std::fs::read_to_string(
            hoocode_code_paths::dispatch_task_dir(dir.path(), "logged-1").join("dispatch-log.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(log["parent_session"], "parent-log");
    let attempts = hoocode_code_subagents::ledger::read_all(dir.path());
    let attempt = attempts
        .iter()
        .find(|a| a.task_id == "logged-1")
        .expect("the attempt is in the ledger");
    assert_eq!(attempt.parent_session.as_deref(), Some("parent-log"));
    p.dispose();
}

/// A resume finds the transcript under the parent, not in the dispatch dir.
#[tokio::test]
async fn resume_continues_a_transcript_under_the_parent_session() {
    let dir = setup();
    let parent = parent_session(dir.path(), "parent-res");
    let transcript = hoocode_code_session::subagents_dir(&parent).join("old-run.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{\"type\":\"session\"}\n").unwrap();
    let p = pool(argv_and_result_recorder(dir.path()), 1, dir.path());
    p.resume(
        "old-run",
        "follow-up",
        DispatchOptions {
            parent_session_file: Some(parent),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let argv = read_argv(dir.path());
    assert_eq!(
        arg_after(&argv, "--session").map(PathBuf::from),
        Some(transcript)
    );
    p.dispose();
}

/// Without a parent, a resume still finds a run's transcript in its dispatch
/// dir (runs from before transcripts moved under the parent).
#[tokio::test]
async fn resume_without_a_parent_still_finds_a_dispatch_dir_transcript() {
    let dir = setup();
    let p = pool(argv_and_result_recorder(dir.path()), 1, dir.path());
    let original = hoocode_code_paths::dispatch_task_dir(dir.path(), "legacy-run");
    std::fs::create_dir_all(&original).unwrap();
    std::fs::write(original.join("session.jsonl"), "{\"type\":\"session\"}\n").unwrap();
    p.resume("legacy-run", "follow-up", DispatchOptions::default())
        .await
        .unwrap();
    let argv = read_argv(dir.path());
    assert_eq!(
        arg_after(&argv, "--session").map(PathBuf::from),
        Some(original.join("session.jsonl"))
    );
    p.dispose();
}

/// The `subagent_run` records in a parent session, oldest first.
fn run_records(parent: &Path) -> Vec<Value> {
    hoocode_code_session::load_entries_from_file(parent)
        .into_iter()
        .filter_map(|entry| match entry {
            hoocode_code_session::FileEntry::Custom {
                custom_type, data, ..
            } if custom_type == "subagent_run" => data,
            _ => None,
        })
        .collect()
}

/// A run records its dispatch (no outcome) and its settle (the outcome) in
/// the parent session, and the description is the task's first line.
#[tokio::test]
async fn a_run_records_its_dispatch_and_its_settle_in_the_parent() {
    let dir = setup();
    let parent = parent_session(dir.path(), "parent-rec");
    let p = pool(argv_and_result_recorder(dir.path()), 1, dir.path());
    p.dispatch(
        "audit the module\nsecond line of the task",
        DispatchOptions {
            force_agent: Some("explore".into()),
            task_id: Some("rec-1".into()),
            parent_session_file: Some(parent.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let records = run_records(&parent);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["taskId"], "rec-1");
    assert_eq!(records[0]["agentType"], "explore");
    assert_eq!(records[0]["description"], "audit the module");
    assert_eq!(records[0]["childFile"], "rec-1.jsonl");
    assert!(records[0]["outcome"].is_null());
    assert_eq!(records[1]["taskId"], "rec-1");
    assert_eq!(records[1]["outcome"], "complete");
    p.dispose();
}

/// A failed run settles with its failure, so the parent does not show it as
/// interrupted.
#[tokio::test]
async fn a_failed_run_records_the_failure_in_the_parent() {
    let dir = setup();
    let parent = parent_session(dir.path(), "parent-fail");
    let p = pool(mock(dir.path(), 1, 0), 1, dir.path());
    let mut t = task("fail-1", "explore", "try");
    t.parent_session_file = Some(parent.clone());
    p.spawn(t).unwrap();
    let result = p.wait_for("fail-1").await.unwrap();
    assert!(!result.ok);
    let records = run_records(&parent);
    assert_eq!(records.len(), 2, "{records:?}");
    assert!(records[1]["outcome"].is_string(), "{records:?}");
    p.dispose();
}

/// A finished run keeps its transcript. Success used to delete the dispatch
/// dir's session; the transcript now lives as long as the parent session.
#[tokio::test]
async fn a_successful_run_keeps_its_transcript() {
    let dir = setup();
    let parent = parent_session(dir.path(), "parent-keep");
    let transcripts = hoocode_code_session::subagents_dir(&parent);
    let transcript = transcripts.join("keep-1.jsonl");
    let exe = script(
        dir.path(),
        "mock-keep.sh",
        &format!(
            "{TASK_ID}\nmkdir -p '{}'\necho '{{}}' > '{}'\nmkdir -p {DIR}/dispatch/$tid\nprintf '%s' '{}' > {DIR}/dispatch/$tid/result.json\necho '{DONE_LINE}'\nexit 0",
            transcripts.display(),
            transcript.display(),
            result_json("kept", "complete", 0.9)
        ),
    );
    let p = pool(exe, 1, dir.path());
    let mut t = task("keep-1", "explore", "work");
    t.parent_session_file = Some(parent.clone());
    p.spawn(t).unwrap();
    let result = p.wait_for("keep-1").await.unwrap();
    assert!(result.ok);
    assert!(transcript.exists(), "a finished run keeps its transcript");
    p.dispose();
}

/// The dispatch-time sweep works on dispatch dirs only: a session's
/// `subagents/` is outside it, however old.
#[test]
fn the_dispatch_sweep_spares_a_sessions_subagents_dir() {
    let dir = setup();
    let cwd = dir.path();
    let parent = parent_session(cwd, "parent-sweep");
    let subdir = hoocode_code_session::subagents_dir(&parent);
    let transcript = subdir.join("old.jsonl");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    set_age(&transcript, 3 * DAY);
    set_age(&subdir, 3 * DAY);
    prune_dispatch_dirs(cwd, 0, DAY);
    assert!(transcript.exists(), "the sweep must not touch subagents/");
}

/// A run is live while the pid its dispatch dir records is a live process. A
/// run whose child is gone (or never started) is not.
#[test]
fn a_run_is_live_only_while_its_recorded_pid_is_alive() {
    let dir = setup();
    let cwd = dir.path();
    let dispatch = hoocode_code_paths::dispatch_task_dir(cwd, "pid-run");
    std::fs::create_dir_all(&dispatch).unwrap();
    assert!(!run_is_live(cwd, "pid-run"), "no pid file, not live");
    std::fs::write(dispatch.join("pid"), std::process::id().to_string()).unwrap();
    assert!(run_is_live(cwd, "pid-run"), "our own pid is alive");
    // Far above any pid this machine hands out: no such process.
    std::fs::write(dispatch.join("pid"), "4194303").unwrap();
    assert!(!run_is_live(cwd, "pid-run"), "a dead pid is not live");
}

/// A task id comes from a session file's record, so it must not reach outside
/// the parent's `subagents/` dir: a `..` id resolves to no transcript, even
/// when the file it names exists.
#[test]
fn a_task_id_that_is_not_a_plain_name_resolves_to_no_transcript() {
    let dir = setup();
    let cwd = dir.path();
    let parent = cwd.join("p.jsonl");
    // The parent's subagents dir: cwd/p/subagents (see subagents_dir).
    let transcripts = cwd.join("p").join("subagents");
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(transcripts.join("run.jsonl"), "{}\n").unwrap();
    // From cwd/p/subagents, "../../outside" is cwd/outside.jsonl.
    std::fs::write(cwd.join("outside.jsonl"), "{}\n").unwrap();

    assert!(run_transcript(cwd, "run", Some(&parent)).is_some());
    for id in ["../../outside", "..", ".", "", "a/b", "a\\b"] {
        assert!(
            run_transcript(cwd, id, Some(&parent)).is_none(),
            "{id:?} must not name a transcript"
        );
    }
}

/// A run resumed once has a newer task id than its transcript's file name, so
/// a resume of it again continues the transcript the caller named, not the
/// file the new id would name.
#[test]
fn a_resumed_run_continues_the_transcript_its_row_names() {
    let dir = setup();
    let cwd = dir.path();
    let parent = cwd.join("p.jsonl");
    let transcripts = cwd.join("p").join("subagents");
    std::fs::create_dir_all(&transcripts).unwrap();
    let named = transcripts.join("run-1.jsonl");
    std::fs::write(&named, "{}\n").unwrap();

    // The second task id names no file: its transcript is run-1.jsonl.
    assert!(run_transcript(cwd, "run-2", Some(&parent)).is_none());
    assert_eq!(
        resume_transcript(cwd, "run-2", Some(&parent), Some(&named)),
        Some(named.clone())
    );
    // Without a named transcript, the task id decides as before.
    assert_eq!(
        resume_transcript(cwd, "run-1", Some(&parent), None),
        Some(named)
    );
    assert!(resume_transcript(cwd, "run-2", Some(&parent), None).is_none());
}

/// The process environment minus any subagent limit override, so a developer's
/// `HOOCODE_SUBAGENT_*` value cannot change what these tests resolve.
fn env_without_limit_overrides() -> HashMap<String, String> {
    crate::root_pool_env()
        .into_iter()
        .filter(|(key, _)| !key.starts_with("HOOCODE_SUBAGENT_"))
        .collect()
}

/// The child's turn cap and deadline come from the resolved limits, which the
/// `subagentMaxTurns` and `subagentDeadlineMinutes` settings set here.
#[tokio::test]
async fn the_child_argv_uses_the_resolved_turn_cap_and_deadline() {
    let dir = setup();
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: argv_recorder(dir.path()),
        max_concurrency: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        env: Some(env_without_limit_overrides()),
        limits: SubagentLimitSettings {
            max_turns: Some(77.0),
            deadline_minutes: Some(10.0),
            ..Default::default()
        },
        ..Default::default()
    });
    write_valid_result(dir.path(), "lim-task");
    p.spawn(task("lim-task", "explore", "scan")).unwrap();
    p.wait_for("lim-task").await.unwrap();
    let argv = read_argv(dir.path());
    assert_eq!(arg_after(&argv, "--max-turns"), Some("77".to_string()));
    assert_eq!(
        arg_after(&argv, "--deadline-ms"),
        Some((10 * 60 * 1000).to_string())
    );
    p.dispose();
}

/// An env override beats the setting for the same limit.
#[tokio::test]
async fn the_env_turn_cap_beats_the_setting_in_the_child_argv() {
    let dir = setup();
    let mut env = env_without_limit_overrides();
    env.insert("HOOCODE_SUBAGENT_MAX_TURNS".into(), "31".into());
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: argv_recorder(dir.path()),
        max_concurrency: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        env: Some(env),
        limits: SubagentLimitSettings {
            max_turns: Some(77.0),
            ..Default::default()
        },
        ..Default::default()
    });
    write_valid_result(dir.path(), "env-task");
    p.spawn(task("env-task", "explore", "scan")).unwrap();
    p.wait_for("env-task").await.unwrap();
    assert_eq!(
        arg_after(&read_argv(dir.path()), "--max-turns"),
        Some("31".to_string())
    );
    p.dispose();
}

/// A task that sets no budget is filled with the resolved one, so the slot and
/// the budget tracker both see it.
#[tokio::test]
async fn an_unset_task_budget_takes_the_resolved_limit() {
    let dir = setup();
    let p = SubagentPool::new(SubagentPoolOptions {
        executable: mock(dir.path(), 0, 200),
        max_concurrency: Some(1),
        cwd: Some(dir.path().to_path_buf()),
        env: Some(env_without_limit_overrides()),
        limits: SubagentLimitSettings {
            token_budget: Some(90_000.0),
            ..Default::default()
        },
        ..Default::default()
    });
    write_valid_result(dir.path(), "budget-task");
    p.spawn(task("budget-task", "explore", "hello")).unwrap();
    let slot = p.slot("budget-task").unwrap();
    assert_eq!(slot.token_budget, 90_000);
    assert!(p.wait_for("budget-task").await.unwrap().ok);
    p.dispose();
}
