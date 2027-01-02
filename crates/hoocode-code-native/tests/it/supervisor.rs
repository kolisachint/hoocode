//! Tier C supervisor tests: start, ready, calls, restarts and shutdown.
//!
//! The helper under test is the echo fixture example in `hoocode-agent-mcp`
//! (`cargo build -p hoocode-agent-mcp --example echo_helper` in test setup;
//! see `common`). Every supervisor here owns a fresh temp home and temp
//! runtime dir, and is shut down at the end of its test.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use hoocode_agent_mcp::{McpError, ToolContent};
use hoocode_code_native::{
    binary_path_overrides, mint_agent, resolve_executable, NativeCallOptions, NativeClient,
    NativeError, Supervisor, SupervisorConfig,
};
use serde_json::{json, Value};

use crate::common::{echo_entry, echo_text, fixture_bin, start_supervisor, TestHelper};

/// Echo through the root client: the text plus the caller identity.
#[tokio::test]
async fn root_echo_returns_root_identity() {
    let helper = TestHelper::start();
    let root = helper.supervisor().root_identity().clone();
    let output = helper
        .supervisor()
        .call_tool(
            "echo",
            "echo",
            json!({"text": "hi"}),
            NativeCallOptions::default(),
        )
        .await
        .expect("echo works");
    let seen = echo_text(&output);
    assert_eq!(seen["text"], "hi");
    assert_eq!(seen["agentId"], "root");
    assert_eq!(seen["parentId"], Value::Null);
    assert_eq!(seen["depth"], 0);
    assert_eq!(seen["metaAgentId"], root.agent_id);
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// Three children plus root, all calling at once: each sees its own identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn children_see_their_own_identity() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor().clone();
    let mut clients = Vec::new();
    for task in ["one", "two", "three"] {
        let identity = supervisor.mint_agent("root", task).expect("mint");
        supervisor
            .register_child("echo", &identity)
            .await
            .expect("register");
        clients.push(
            NativeClient::connect(
                supervisor.ensure("echo").await.expect("socket"),
                "echo",
                &identity,
            )
            .await
            .expect("connect"),
        );
    }
    let mut set = tokio::task::JoinSet::new();
    set.spawn({
        let supervisor = supervisor.clone();
        async move {
            (
                "root".to_owned(),
                supervisor
                    .call_tool(
                        "echo",
                        "echo",
                        json!({"text": "root"}),
                        NativeCallOptions::default(),
                    )
                    .await,
            )
        }
    });
    for (index, client) in clients.into_iter().enumerate() {
        set.spawn(async move {
            (
                format!("root/{}", ["one", "two", "three"][index]),
                client
                    .call_tool(
                        "echo",
                        json!({"text": format!("child-{index}")}),
                        NativeCallOptions::default(),
                    )
                    .await,
            )
        });
    }
    while let Some(joined) = set.join_next().await {
        let (agent_id, result) = joined.expect("task");
        let seen = echo_text(&result.expect("echo"));
        assert_eq!(seen["agentId"], agent_id);
        assert_eq!(seen["metaAgentId"], agent_id);
        if agent_id == "root" {
            assert_eq!(seen["parentId"], Value::Null);
            assert_eq!(seen["depth"], 0);
        } else {
            assert_eq!(seen["parentId"], "root");
            assert_eq!(seen["depth"], 1);
        }
    }
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// A token the helper never saw is rejected with 401 (`Unauthorized`).
#[tokio::test]
async fn unknown_token_is_rejected() {
    let helper = TestHelper::start();
    let socket = helper.supervisor().ensure("echo").await.expect("socket");
    let stranger = hoocode_code_native::AgentIdentity {
        agent_id: "intruder".to_owned(),
        parent_id: None,
        depth: 0,
        token: hoocode_code_native::new_token(),
    };
    let error = NativeClient::connect(socket, "echo", &stranger)
        .await
        .expect_err("unknown token is rejected");
    assert!(
        matches!(error, NativeError::Mcp(McpError::Unauthorized(_))),
        "{error:?}"
    );
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// `agentStarted` with a parent that is not the sender's id is rejected
/// helper-side: the token never becomes usable.
#[tokio::test]
async fn agent_started_with_wrong_parent_is_rejected() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor();
    let mut wrong = mint_agent(supervisor.root_identity(), "sneaky");
    wrong.parent_id = Some("someone-else".to_owned());
    supervisor
        .register_child("echo", &wrong)
        .await
        .expect("the notification itself is fire-and-forget");
    let socket = supervisor.ensure("echo").await.expect("socket");
    let error = NativeClient::connect(socket, "echo", &wrong)
        .await
        .expect_err("rejected token stays unknown");
    assert!(
        matches!(error, NativeError::Mcp(McpError::Unauthorized(_))),
        "{error:?}"
    );
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// `crash` kills the helper mid-call: the call fails saying the call may or
/// may not have run, without restarting or replaying. The next call
/// restarts the helper once, and the registered child is re-sent (its token
/// works again).
///
/// `register_child` above already started the helper, so `before` counts
/// that start: the crash itself must not restart (no replay), and the next
/// echo call restarts exactly once.
#[tokio::test]
async fn crashing_call_errors_and_next_call_restarts() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor();
    let child = supervisor.mint_agent("root", "task").expect("mint");
    supervisor
        .register_child("echo", &child)
        .await
        .expect("register");
    let before = supervisor.spawn_count("echo");
    let error = supervisor
        .call_tool("echo", "crash", json!({}), NativeCallOptions::default())
        .await
        .expect_err("crash kills the in-flight call");
    assert!(
        format!("{error:?}").contains("may or may not have run"),
        "{error:?}"
    );
    // The crash kills the in-flight call without restarting: nothing is replayed.
    assert_eq!(supervisor.spawn_count("echo"), before);
    let output = supervisor
        .call_tool(
            "echo",
            "echo",
            json!({"text": "after"}),
            NativeCallOptions::default(),
        )
        .await
        .expect("the next call restarts");
    assert_eq!(echo_text(&output)["text"], "after");
    assert_eq!(supervisor.spawn_count("echo"), before + 1);
    // The child was re-registered by the restart: its token still works.
    let socket = supervisor.ensure("echo").await.expect("socket");
    let client = NativeClient::connect(socket, "echo", &child)
        .await
        .expect("child token works after restart");
    let seen = echo_text(
        &client
            .call_tool(
                "echo",
                json!({"text": "child"}),
                NativeCallOptions::default(),
            )
            .await
            .expect("child echo"),
    );
    assert_eq!(seen["agentId"], "root/task");
    assert_eq!(seen["parentId"], "root");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// A helper that always crashes exhausts its restart budget and stays down.
/// Each crashing call fails without restarting; the next call spends one
/// restart.
#[tokio::test]
async fn restart_budget_goes_down() {
    let helper = TestHelper::start_with(SupervisorConfig {
        max_restarts: 2,
        restart_window: Duration::from_secs(60),
        ..SupervisorConfig::for_tests()
    });
    let supervisor = helper.supervisor();
    // Crash-restart cycles spend the budget. After it is spent every call
    // reports the helper as down.
    let mut down = None;
    for _ in 0..6 {
        supervisor
            .call_tool("echo", "crash", json!({}), NativeCallOptions::default())
            .await
            .expect_err("crash kills the in-flight call");
        match supervisor
            .call_tool(
                "echo",
                "echo",
                json!({"text": "hi"}),
                NativeCallOptions::default(),
            )
            .await
        {
            Err(NativeError::Down { plugin, reason }) => {
                down = Some((plugin, reason));
                break;
            }
            Err(error) => panic!("echo after a crash restarts: {error:?}"),
            Ok(_) => {}
        }
    }
    let (plugin, reason) = down.expect("the helper goes down");
    assert_eq!(plugin, "echo");
    assert!(
        reason.contains("stopped 2 times"),
        "the reason names the budget: {reason}"
    );
    let error = supervisor
        .call_tool(
            "echo",
            "echo",
            json!({"text": "hi"}),
            NativeCallOptions::default(),
        )
        .await
        .expect_err("down stays down");
    assert!(matches!(error, NativeError::Down { .. }), "{error:?}");
    assert!(
        format!("{error}").contains("echo helper is down"),
        "{error}"
    );
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// A helper that gives up while it starts ends the wait at once, with its own last words.
#[tokio::test]
async fn a_helper_that_exits_early_says_why() {
    let dir = tempfile::tempdir().expect("tempdir");
    let entry = crate::common::shell_entry(dir.path(), "quits", "echo 'no Chromium found' >&2");
    let supervisor = Supervisor::new(
        dir.path().join("home"),
        vec![entry],
        HashMap::new(),
        SupervisorConfig {
            ready_timeout: Duration::from_secs(30),
            ..SupervisorConfig::for_tests()
        },
    )
    .expect("supervisor");
    let started = std::time::Instant::now();
    let error = supervisor.ensure("quits").await.expect_err("it exited");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        error
            .to_string()
            .contains("quits could not start: no Chromium found"),
        "{error}"
    );
}

/// Once the restarts are used up a call still says what stopped the helper, and when the window
/// has passed the helper gets a new try: what stopped it may be put right by then.
#[tokio::test]
async fn a_used_up_budget_keeps_the_reason_and_recovers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let entry = crate::common::shell_entry(dir.path(), "quits", "echo 'quits: no Chrome' >&2");
    let supervisor = Supervisor::new(
        dir.path().join("home"),
        vec![entry],
        HashMap::new(),
        SupervisorConfig {
            ready_timeout: Duration::from_secs(30),
            max_restarts: 1,
            restart_window: Duration::from_secs(3),
            ..SupervisorConfig::for_tests()
        },
    )
    .expect("supervisor");
    for _ in 0..2 {
        let error = supervisor.ensure("quits").await.expect_err("it exited");
        assert_eq!(error.to_string(), "quits could not start: no Chrome");
    }
    let error = supervisor
        .ensure("quits")
        .await
        .expect_err("budget used up");
    assert!(matches!(error, NativeError::Down { .. }), "{error:?}");
    assert!(error.to_string().contains("no Chrome"), "{error}");
    assert_eq!(supervisor.spawn_count("quits"), 3);
    tokio::time::sleep(Duration::from_millis(3100)).await;
    let error = supervisor.ensure("quits").await.expect_err("it exited");
    assert!(matches!(error, NativeError::Spawn(_)), "{error:?}");
}

/// The ready timeout fails cleanly when the process never serves: it starts fine but creates no
/// socket.
#[tokio::test]
async fn ready_timeout_errors_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let entry = crate::common::sleep_entry(dir.path());
    let supervisor = Supervisor::new(
        dir.path().join("home"),
        vec![entry],
        HashMap::new(),
        SupervisorConfig {
            ready_timeout: Duration::from_millis(300),
            ..SupervisorConfig::for_tests()
        },
    )
    .expect("supervisor");
    let error = supervisor.ensure("sleep").await.expect_err("no socket");
    assert!(
        matches!(
            error,
            NativeError::Timeout { ref plugin, .. } if plugin == "sleep"
        ),
        "{error:?}"
    );
    assert_eq!(supervisor.spawn_count("sleep"), 1);
    supervisor.shutdown().await.expect("shutdown");
}

/// Shutdown sends `sessionEnding` (the fixture writes a receipt marker) and
/// removes the runtime dir. Idempotent; calls after it fail.
#[tokio::test]
async fn shutdown_sends_session_ending_and_removes_the_dir() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor().clone();
    supervisor.ensure("echo").await.expect("start");
    let runtime = supervisor.runtime_dir().expect("created by ensure");
    assert!(runtime.exists());
    supervisor.shutdown().await.expect("shutdown");
    assert!(!runtime.exists(), "the runtime dir is removed");
    assert!(
        helper
            .receipt_dir()
            .join("session-ending.received")
            .exists(),
        "the helper saw sessionEnding"
    );
    supervisor.shutdown().await.expect("shutdown again");
    let error = supervisor.ensure("echo").await.expect_err("shut down");
    assert!(matches!(error, NativeError::Down { .. }), "{error:?}");
}

/// A missing executable fails fast with a spawn error, not a timeout.
#[tokio::test]
async fn missing_binary_fails_fast() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut entry = crate::common::sleep_entry(dir.path());
    entry.helper.launch.command = "/nonexistent/hoo-helper".to_owned();
    entry.plugin = "missing".to_owned();
    let supervisor = Supervisor::new(
        dir.path().join("home"),
        vec![entry],
        HashMap::new(),
        SupervisorConfig::for_tests(),
    )
    .expect("supervisor");
    let error = supervisor.ensure("missing").await.expect_err("no binary");
    assert!(matches!(error, NativeError::Spawn(_)), "{error:?}");
    supervisor.shutdown().await.expect("shutdown");
}

/// `binaryPath` wins over the manifest command: the launch command here does
/// not exist, so only the override can start the helper.
#[tokio::test]
async fn binary_path_override_is_used() {
    let helper = TestHelper::start();
    let fixture = fixture_bin();
    let mut entry = TestHelper::entry(helper.dir(), &fixture);
    entry.plugin = "via-setting".to_owned();
    entry.helper.launch.command = "/nonexistent/hoo-helper".to_owned();
    let supervisor = Supervisor::new(
        helper.dir().join("home"),
        vec![entry],
        HashMap::from([("via-setting".to_owned(), fixture)]),
        SupervisorConfig::for_tests(),
    )
    .expect("supervisor");
    let output = supervisor
        .call_tool(
            "via-setting",
            "echo",
            json!({"text": "override"}),
            NativeCallOptions::default(),
        )
        .await
        .expect("override starts the helper");
    assert_eq!(echo_text(&output)["text"], "override");
    supervisor.shutdown().await.expect("shutdown");
}

/// A relative `binaryPath` is ignored (with a warning) and resolution falls
/// through to the manifest command.
#[tokio::test]
async fn relative_binary_path_is_ignored() {
    let settings = serde_json::json!({
        "nativeHelpers": {"echo": {"binaryPath": "relative/path"}}
    });
    let (overrides, warnings) = binary_path_overrides(&settings);
    assert!(overrides.is_empty());
    assert_eq!(warnings.len(), 1);
    let dir = tempfile::tempdir().expect("tempdir");
    let entry = echo_entry(dir.path(), "echo", &fixture_bin());
    let path = resolve_executable(dir.path(), &entry, &overrides, &reqwest::Client::new())
        .await
        .expect("falls through to the command");
    assert_eq!(path, fixture_bin());
}

/// Unknown plugins fail with `UnknownPlugin`, before any spawn.
#[tokio::test]
async fn unknown_plugin_fails() {
    let helper = TestHelper::start();
    let error = helper
        .supervisor()
        .ensure("nope")
        .await
        .expect_err("unknown plugin");
    assert!(matches!(error, NativeError::UnknownPlugin(_)), "{error:?}");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// No helper starts before first use: no socket, no process, no runtime dir
/// at all. The dir is created lazily on first `ensure`.
#[tokio::test]
async fn nothing_starts_before_first_use() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor();
    assert_eq!(supervisor.spawn_count("echo"), 0);
    assert!(
        supervisor.runtime_dir().is_none(),
        "no runtime dir before first use"
    );
    supervisor.ensure("echo").await.expect("start");
    assert_eq!(supervisor.spawn_count("echo"), 1);
    let dir = supervisor.runtime_dir().expect("created by ensure");
    assert!(dir.exists());
    let entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("runtime dir exists")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert!(!entries.is_empty(), "the socket and log are created");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// Concurrent `register_child`/`notify` traffic while `ensure` and calls run
/// never kills the healthy helper: only one process ever starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_register_and_calls_start_one_process() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor().clone();
    let mut set = tokio::task::JoinSet::new();
    for index in 0..16 {
        let supervisor = supervisor.clone();
        set.spawn(async move {
            for _ in 0..5 {
                supervisor.ensure("echo").await.expect("ensure");
                supervisor
                    .call_tool(
                        "echo",
                        "echo",
                        json!({"text": "hi"}),
                        NativeCallOptions::default(),
                    )
                    .await
                    .expect("echo");
                let child = supervisor
                    .mint_agent("root", &format!("task-{index}"))
                    .expect("mint");
                supervisor
                    .register_child("echo", &child)
                    .await
                    .expect("register");
            }
            supervisor
                .end_agent(&format!("root/task-{index}"))
                .await
                .expect("end");
        });
    }
    while let Some(joined) = set.join_next().await {
        joined.expect("task");
    }
    assert_eq!(supervisor.spawn_count("echo"), 1, "no spurious restarts");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// A cancelled call fails at once with a cancellation error, without
/// starting anything; the supervisor still works afterwards.
#[tokio::test]
async fn cancelled_call_fails_fast() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor();
    let before = supervisor.spawn_count("echo");
    let error = supervisor
        .call_tool(
            "echo",
            "echo",
            json!({"text": "hi"}),
            NativeCallOptions::cancelled(),
        )
        .await
        .expect_err("cancelled");
    assert!(
        matches!(error, NativeError::Mcp(McpError::Cancelled)),
        "{error:?}"
    );
    assert_eq!(
        supervisor.spawn_count("echo"),
        before,
        "a cancelled call starts nothing"
    );
    supervisor.ensure("echo").await.expect("start");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// Cancelling a call in flight aborts it promptly; the helper survives and
/// still answers afterwards.
#[tokio::test]
async fn cancelling_an_in_flight_call_aborts_it() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor().clone();
    supervisor.ensure("echo").await.expect("start");
    let cancel = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn({
        let supervisor = supervisor.clone();
        let cancel = cancel.clone();
        async move {
            supervisor
                .call_tool(
                    "echo",
                    "sleep",
                    json!({"ms": 30_000}),
                    NativeCallOptions { cancel },
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    cancel.cancel();
    let error = worker.await.expect("join").expect_err("cancelled");
    assert!(
        matches!(error, NativeError::Mcp(McpError::Cancelled)),
        "{error:?}"
    );
    let output = supervisor
        .call_tool(
            "echo",
            "echo",
            json!({"text": "alive"}),
            NativeCallOptions::default(),
        )
        .await
        .expect("the helper still answers");
    assert_eq!(echo_text(&output)["text"], "alive");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// Ten concurrent first calls start exactly one process.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_first_calls_start_one_process() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor().clone();
    let mut set = tokio::task::JoinSet::new();
    for index in 0..10 {
        let supervisor = supervisor.clone();
        set.spawn(async move {
            supervisor
                .call_tool(
                    "echo",
                    "echo",
                    json!({"text": format!("call-{index}")}),
                    NativeCallOptions::default(),
                )
                .await
        });
    }
    while let Some(joined) = set.join_next().await {
        let output = joined.expect("task").expect("echo");
        assert!(!output.is_error);
    }
    assert_eq!(supervisor.spawn_count("echo"), 1);
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// Two plugins starting at once share one runtime dir: the check, the
/// creation and the store hold one lock, so the second start sees the
/// first's dir instead of creating its own and leaking it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_plugin_starts_share_one_runtime_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = fixture_bin();
    let supervisor = std::sync::Arc::new(
        Supervisor::new(
            dir.path().join("home"),
            vec![
                echo_entry(dir.path(), "echo", &bin),
                echo_entry(dir.path(), "echo2", &bin),
            ],
            HashMap::new(),
            SupervisorConfig::for_tests(),
        )
        .expect("supervisor"),
    );
    let (one, two) = tokio::join!(supervisor.ensure("echo"), supervisor.ensure("echo2"),);
    let one = one.expect("first start");
    let two = two.expect("second start");
    assert_eq!(
        one.parent(),
        two.parent(),
        "both helpers start in one runtime dir"
    );
    assert_eq!(
        one.parent().map(|dir| dir.to_path_buf()),
        supervisor.runtime_dir(),
        "the runtime dir is the shared one"
    );
    supervisor.shutdown().await.expect("shutdown");
}

/// The helper's stderr lands in the plugin log (the fixture logs a startup line).
#[tokio::test]
async fn helper_output_goes_to_the_log() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor();
    supervisor.ensure("echo").await.expect("start");
    let log = supervisor
        .runtime_dir()
        .expect("created by ensure")
        .join("echo.log");
    let text = std::fs::read_to_string(&log).expect("log");
    assert!(text.contains("echo_helper: listening"), "{text}");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// `end_agent` notifies every helper the agent registered with, then forgets
/// it: a later restart does not re-send it.
#[tokio::test]
async fn end_agent_forgets_the_agent() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor();
    let child = supervisor.mint_agent("root", "short").expect("mint");
    supervisor
        .register_child("echo", &child)
        .await
        .expect("register");
    supervisor.end_agent(&child.agent_id).await.expect("end");
    // Crash the helper: the restart must not re-send the ended agent.
    supervisor
        .call_tool("echo", "crash", json!({}), NativeCallOptions::default())
        .await
        .expect_err("crash");
    supervisor
        .call_tool(
            "echo",
            "echo",
            json!({"text": "back"}),
            NativeCallOptions::default(),
        )
        .await
        .expect("restart");
    let socket = supervisor.ensure("echo").await.expect("socket");
    let error = NativeClient::connect(socket, "echo", &child)
        .await
        .expect_err("ended agent stays gone");
    assert!(
        matches!(error, NativeError::Mcp(McpError::Unauthorized(_))),
        "{error:?}"
    );
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// `start_supervisor` builds a supervisor from parts.
#[tokio::test]
async fn parts_build_a_working_supervisor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let supervisor = start_supervisor(dir.path(), SupervisorConfig::for_tests());
    let output = supervisor
        .call_tool(
            "echo",
            "echo",
            json!({"text": "parts"}),
            NativeCallOptions::default(),
        )
        .await
        .expect("echo");
    assert_eq!(echo_text(&output)["text"], "parts");
    supervisor.shutdown().await.expect("shutdown");
}

/// `sleep {ms}` waits before answering (used to hold calls open).
#[tokio::test]
async fn sleep_waits_then_answers() {
    let helper = TestHelper::start();
    let output = helper
        .supervisor()
        .call_tool(
            "echo",
            "sleep",
            json!({"ms": 200}),
            NativeCallOptions::default(),
        )
        .await
        .expect("sleep");
    let [ToolContent::Text(text), ..] = &output.content[..] else {
        panic!("sleep answers text");
    };
    let seen: Value = serde_json::from_str(text).expect("JSON");
    assert_eq!(seen["sleptMs"], 200);
    assert_eq!(seen["agentId"], "root");
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// `has_shared_helpers` gates the child env: only a shared helper means
/// subagents get agent identities.
#[test]
fn shared_helpers_gate_the_child_env() {
    use crate::common::echo_entry;
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = crate::common::fixture_bin();
    let mut unshared = echo_entry(dir.path(), "echo", &exe);
    unshared.helper.spec.shared = false;
    let supervisor = Supervisor::new(
        dir.path().join("home"),
        vec![unshared],
        HashMap::new(),
        SupervisorConfig::for_tests(),
    )
    .expect("supervisor");
    assert!(!supervisor.has_shared_helpers());
    assert!(supervisor.has_helpers());
    let shared = echo_entry(dir.path(), "echo", &exe);
    assert!(shared.helper.spec.shared);
    let supervisor = Supervisor::new(
        dir.path().join("home"),
        vec![shared],
        HashMap::new(),
        SupervisorConfig::for_tests(),
    )
    .expect("supervisor");
    assert!(supervisor.has_shared_helpers());
    if let Some(dir) = supervisor.runtime_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The helper exits when its parent pid is gone: spawn it with a fake
/// short-lived parent, reap that parent, and the helper must follow.
#[tokio::test]
async fn helper_exits_when_its_parent_pid_is_gone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("helper.sock");
    let mut parent = tokio::process::Command::new("/bin/sleep")
        .arg("0.2")
        .spawn()
        .expect("sleep");
    let pid = parent.id().expect("pid");
    let mut helper = tokio::process::Command::new(fixture_bin())
        .arg("--parent-pid")
        .arg(pid.to_string())
        .env("HOOCODE_HELPER_SOCKET", &socket)
        .env("HOOCODE_HELPER_TOKEN", "token")
        .env("HOOCODE_AGENT_ID", "root")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("helper");
    // Reap the parent: the pid is really gone (a zombie would still answer kill).
    let _ = parent.wait().await;
    let status = tokio::time::timeout(Duration::from_secs(10), helper.wait())
        .await
        .expect("the helper exits when its parent is gone");
    assert!(status.expect("exit status").success());
}

/// `ensure_with_exe` reads the exe while the slot lock is held: concurrent
/// ensures all get the socket and the exe, and only one process starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_ensure_with_exe_gives_every_caller_the_exe() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor().clone();
    let expected_exe = fixture_bin();
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let supervisor = supervisor.clone();
        set.spawn(async move {
            let mut last = None;
            for _ in 0..10 {
                last = Some(supervisor.ensure_with_exe("echo").await);
            }
            last.expect("at least one ensure")
        });
    }
    let mut sockets = Vec::new();
    while let Some(joined) = set.join_next().await {
        let (socket, exe) = joined.expect("task").expect("ensure");
        assert_eq!(exe, expected_exe, "every caller gets the exe");
        assert!(socket.exists(), "the socket is real");
        sockets.push(socket);
    }
    assert_eq!(sockets.len(), 16);
    let first = &sockets[0];
    assert!(
        sockets.iter().all(|socket| socket == first),
        "one helper serves every caller"
    );
    assert_eq!(supervisor.spawn_count("echo"), 1, "one process starts");
    assert_eq!(
        supervisor.live_helpers().get("echo"),
        Some(&(first.clone(), expected_exe)),
        "the snapshot matches the answers"
    );
    helper.supervisor().shutdown().await.expect("shutdown");
}

/// The live snapshot never loses a running helper under contention: once
/// started, every `live_helpers`/`live_sockets`/`helper_exe` read sees it
/// until shutdown, even while ensures, calls and registrations contend on
/// the slot locks. The Shell spawn hook reads the same snapshot, so the
/// `HOOCODE_HELPER_SOCKET_<PLUGIN>` and `HOOCODE_HELPER_BIN_<PLUGIN>` vars
/// never drop out mid-session either.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn live_snapshot_survives_concurrent_churn() {
    let helper = TestHelper::start();
    let supervisor = helper.supervisor().clone();
    let (socket, exe) = supervisor.ensure_with_exe("echo").await.expect("start");
    let mut set = tokio::task::JoinSet::new();
    for index in 0..4 {
        let supervisor = supervisor.clone();
        set.spawn(async move {
            for round in 0..20 {
                supervisor.ensure("echo").await.expect("ensure");
                supervisor
                    .call_tool(
                        "echo",
                        "echo",
                        json!({"text": "churn"}),
                        NativeCallOptions::default(),
                    )
                    .await
                    .expect("echo");
                let child = supervisor
                    .mint_agent("root", &format!("churn-{index}-{round}"))
                    .expect("mint");
                supervisor
                    .register_child("echo", &child)
                    .await
                    .expect("register");
            }
        });
    }
    for _ in 0..4 {
        let supervisor = supervisor.clone();
        let (socket, exe) = (socket.clone(), exe.clone());
        set.spawn(async move {
            for _ in 0..500 {
                assert_eq!(
                    supervisor.live_helpers().get("echo"),
                    Some(&(socket.clone(), exe.clone())),
                    "the snapshot never loses a live helper"
                );
                assert_eq!(supervisor.live_sockets().get("echo"), Some(&socket));
                assert_eq!(supervisor.helper_exe("echo"), Some(exe.clone()));
            }
        });
    }
    while let Some(joined) = set.join_next().await {
        joined.expect("task");
    }
    assert_eq!(supervisor.spawn_count("echo"), 1, "no spurious restarts");
    supervisor.shutdown().await.expect("shutdown");
    assert!(
        supervisor.live_helpers().is_empty(),
        "shutdown clears the snapshot"
    );
    assert!(supervisor.live_sockets().is_empty());
    assert_eq!(supervisor.helper_exe("echo"), None);
}
