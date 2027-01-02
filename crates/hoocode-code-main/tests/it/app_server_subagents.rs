#![allow(clippy::disallowed_methods)] // test code: std::process and a thread to read the server's stdout
//! A subagent's request for approval over `hoocode app-server`, with the real binary at every
//! level: the client is asked whatever the depth, hears who asks, and its answer reaches the
//! subagent that asked. The model is the in-process mock LLM, with one script per agent.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::support::mock_llm::MockLlm;

const WAIT: Duration = Duration::from_secs(60);

struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<Value>,
    /// Everything received, in order.
    seen: Vec<Value>,
    next: u64,
    work: PathBuf,
    thread: String,
    _root: tempfile::TempDir,
    _mock: MockLlm,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(routes: Vec<(&'static str, Vec<Value>)>, thread_params: Value) -> Self {
        let root = tempfile::Builder::new()
            .prefix("app-server-subagents-")
            .tempdir()
            .unwrap();
        let base = root.path().canonicalize().unwrap();
        let (home, work) = (base.join("home"), base.join("work"));
        fs::create_dir_all(home.join(".hoocode")).unwrap();
        fs::create_dir_all(&work).unwrap();
        let mock = MockLlm::start_routed(routes);
        let models = json!({"providers": {"mock": {
            "baseUrl": format!("http://127.0.0.1:{}/v1", mock.port),
            "api": "openai-completions", "apiKey": "mock-key",
            "models": [{"id": "mock-model", "name": "Mock Model", "contextWindow": 128000, "maxTokens": 4096}],
        }}});
        fs::write(home.join(".hoocode/models.json"), models.to_string()).unwrap();
        let settings = json!({"autoNameSessions": false});
        fs::write(home.join(".hoocode/settings.json"), settings.to_string()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_hoocode"))
            .args(["app-server", "--provider", "mock", "--model", "mock-model"])
            .current_dir(&work)
            .env_clear()
            .env("HOME", &home)
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or("/usr/bin:/bin".into()),
            )
            .env("LANG", "C.UTF-8")
            .env("TZ", "UTC")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run hoocode app-server");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(value) = serde_json::from_str(&line) else {
                    continue;
                };
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        let mut server = Self {
            child,
            stdin,
            lines,
            seen: Vec::new(),
            next: 1000,
            work,
            thread: String::new(),
            _root: root,
            _mock: mock,
        };
        server.request(
            "initialize",
            json!({"clientInfo": {"name": "test", "version": "1"}}),
        );
        let started = server.request("thread/start", thread_params);
        server.thread = started["thread"]["id"].as_str().unwrap().to_string();
        server
    }

    fn send(&mut self, value: Value) {
        writeln!(self.stdin, "{value}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({"id": id, "method": method, "params": params}));
        let reply = self.until("a reply", |v| v["id"] == id && v.get("method").is_none());
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }

    fn turn(&mut self, text: &str) -> String {
        let thread = self.thread.clone();
        let started = self.request(
            "turn/start",
            json!({"threadId": thread, "input": [{"type": "text", "text": text}]}),
        );
        started["turn"]["id"].as_str().unwrap().to_string()
    }

    /// The next message `wanted` takes. What comes before it is kept in `seen`.
    fn until(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + WAIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let value = self.lines.recv_timeout(left).unwrap_or_else(|_| {
                panic!("no {what}; the last messages: {:#?}", {
                    let from = self.seen.len().saturating_sub(12);
                    &self.seen[from..]
                })
            });
            self.seen.push(value.clone());
            if wanted(&value) {
                return value;
            }
        }
    }

    fn approval(&mut self) -> Value {
        self.until("request for approval", |v| {
            v["method"]
                .as_str()
                .is_some_and(|m| m.ends_with("/requestApproval"))
        })
    }

    fn answer(&mut self, request: &Value, decision: &str) {
        self.send(json!({"id": request["id"], "result": {"decision": decision}}));
    }

    fn completed(&mut self) -> Value {
        self.until("end of the turn", |v| v["method"] == "turn/completed")["params"]["turn"].clone()
    }

    /// The subagents of each `turn/subagents/updated` so far.
    fn subagents(&self) -> Vec<Vec<Value>> {
        self.seen
            .iter()
            .filter(|v| v["method"] == "turn/subagents/updated")
            .map(|v| v["params"]["subagents"].as_array().unwrap().clone())
            .collect()
    }
}

fn agent(prompt: &str, description: &str) -> Value {
    json!({"name": "Agent", "arguments": {
        "description": description, "prompt": prompt, "subagent_type": "general-purpose",
    }})
}

fn shell(command: &str) -> Value {
    json!({"tool_calls": [{"name": "Shell", "arguments": {"command": command}}]})
}

fn says(text: &str) -> Value {
    json!({ "text": text })
}

/// Three levels below the thread, the deepest one runs a command. The client is asked once, with
/// the whole way down named, and the command runs on its yes.
#[test]
fn the_deepest_subagent_asks_the_client_and_gets_its_answer() {
    let mut s = Server::start(
        vec![
            (
                "level-three",
                vec![shell("echo deep > deep.txt"), says("wrote it")],
            ),
            (
                "level-two",
                vec![
                    json!({"tool_calls": [agent("level-three", "Write the file")]}),
                    says("two done"),
                    says("two done"),
                ],
            ),
            (
                "level-one",
                vec![
                    json!({"tool_calls": [agent("level-two", "Look after the file")]}),
                    says("one done"),
                    says("one done"),
                ],
            ),
            (
                "begin",
                vec![
                    json!({"tool_calls": [agent("level-one", "Get the file made")]}),
                    says("waiting"),
                    says("all done"),
                ],
            ),
        ],
        json!({}),
    );
    s.turn("begin");
    let ask = s.approval();
    let params = &ask["params"];
    assert_eq!(ask["method"], "item/commandExecution/requestApproval");
    assert_eq!(params["command"], "echo deep > deep.txt");
    let asker = &params["subagent"];
    assert_eq!(asker["depth"], 3, "{params}");
    assert_eq!(
        asker["path"],
        json!(["general-purpose", "general-purpose", "general-purpose"])
    );
    assert_eq!(asker["task"], "Write the file");
    // The request hangs on the thread's own `Agent` call, which the client has seen.
    let item = params["itemId"].clone();
    assert!(
        s.seen.iter().any(|v| v["method"] == "item/started"
            && v["params"]["item"]["id"] == item
            && v["params"]["item"]["tool"] == "Agent"),
        "{item}"
    );
    assert!(
        !s.work.join("deep.txt").exists(),
        "it ran before the answer"
    );

    // The list says who waits, and it is the one that asks.
    let waits = |v: &Value| {
        v["method"] == "turn/subagents/updated"
            && v["params"]["subagents"]
                .as_array()
                .is_some_and(|list| list.iter().any(|a| a["state"] == "waiting"))
    };
    let update = match s.seen.iter().rev().find(|v| waits(v)) {
        Some(update) => update.clone(),
        None => s.until("a subagent that waits", waits),
    };
    let list = update["params"]["subagents"].as_array().unwrap();
    let waiting: Vec<&Value> = list.iter().filter(|a| a["state"] == "waiting").collect();
    assert_eq!(waiting.len(), 1, "{list:#?}");
    assert_eq!(waiting[0]["id"], asker["id"]);
    assert_eq!(waiting[0]["depth"], 3);

    s.answer(&ask, "accept");
    let turn = s.completed();
    assert_eq!(turn["status"], "completed", "{turn}");
    assert!(s.work.join("deep.txt").exists(), "the allowed command runs");
    let last = s.subagents().pop().expect("an update");
    assert_eq!(last.len(), 3);
    assert!(
        last.iter()
            .all(|a| a["state"] == "done" && a["endedAtMs"].is_i64()),
        "{last:#?}"
    );
}

/// Two subagents ask at once. Each answer goes back to the one that asked, and a no to one is
/// not a no to the other, nor to the thread's own call.
#[test]
fn two_subagents_ask_at_once_and_each_gets_its_own_answer() {
    let mut s = Server::start(
        vec![
            (
                "make-apple",
                vec![shell("echo apple > apple.txt"), says("apple done")],
            ),
            (
                "make-pear",
                vec![shell("echo pear > pear.txt"), says("pear done")],
            ),
            (
                "begin",
                vec![
                    json!({"tool_calls": [agent("make-apple", "Apples"), agent("make-pear", "Pears")]}),
                    says("waiting"),
                    says("done"),
                    says("done"),
                ],
            ),
        ],
        json!({}),
    );
    s.turn("begin");
    let (one, two) = (s.approval(), s.approval());
    assert_ne!(one["id"], two["id"]);
    assert_ne!(one["params"]["itemId"], two["params"]["itemId"]);
    for ask in [&two, &one] {
        let apple = ask["params"]["command"] == "echo apple > apple.txt";
        assert_eq!(
            ask["params"]["subagent"]["task"],
            if apple { "Apples" } else { "Pears" }
        );
        s.answer(ask, if apple { "decline" } else { "accept" });
    }
    let turn = s.completed();
    assert_eq!(turn["status"], "completed");
    assert!(!s.work.join("apple.txt").exists(), "the declined one ran");
    assert!(
        s.work.join("pear.txt").exists(),
        "the accepted one did not run"
    );
    let agents: Vec<&Value> = turn["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["tool"] == "Agent")
        .collect();
    assert!(agents.iter().all(|i| i["state"] == "done"), "{agents:#?}");
}

/// "Always" to one answers the other too, and later calls of the tool ask no more.
#[test]
fn always_to_one_subagent_covers_the_others_that_wait() {
    let mut s = Server::start(
        vec![
            (
                "make-apple",
                vec![shell("echo apple > apple.txt"), says("apple done")],
            ),
            (
                "make-pear",
                vec![shell("echo pear > pear.txt"), says("pear done")],
            ),
            (
                "begin",
                vec![
                    json!({"tool_calls": [agent("make-apple", "Apples"), agent("make-pear", "Pears")]}),
                    says("waiting"),
                    says("done"),
                    says("done"),
                ],
            ),
        ],
        json!({}),
    );
    s.turn("begin");
    let (one, two) = (s.approval(), s.approval());
    s.answer(&one, "acceptForSession");
    let resolved = |v: &Value| {
        v["method"] == "serverRequest/resolved" && v["params"]["requestId"] == two["id"]
    };
    s.until("the other request to go", resolved);
    assert_eq!(s.completed()["status"], "completed");
    assert!(s.work.join("apple.txt").exists() && s.work.join("pear.txt").exists());
}

/// Stop while a subagent waits: the question goes, the turn ends, and nothing runs.
#[test]
fn stop_while_a_subagent_waits_ends_the_turn() {
    let mut s = Server::start(
        vec![
            ("level-two", vec![shell("echo no > no.txt"), says("done")]),
            (
                "level-one",
                vec![
                    json!({"tool_calls": [agent("level-two", "Write it")]}),
                    says("one"),
                    says("one"),
                ],
            ),
            (
                "begin",
                vec![
                    json!({"tool_calls": [agent("level-one", "Get it written")]}),
                    says("waiting"),
                    says("done"),
                ],
            ),
        ],
        json!({}),
    );
    let turn = s.turn("begin");
    let ask = s.approval();
    let thread = s.thread.clone();
    s.request(
        "turn/interrupt",
        json!({"threadId": thread, "turnId": turn}),
    );
    assert_eq!(s.completed()["status"], "interrupted");
    assert!(s
        .seen
        .iter()
        .any(|v| v["method"] == "serverRequest/resolved" && v["params"]["requestId"] == ask["id"]));
    s.answer(&ask, "accept");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!s.work.join("no.txt").exists());
    let last = s.subagents().pop().expect("an update");
    assert!(last.iter().all(|a| a["state"] == "stopped"), "{last:#?}");
}

/// The thread's own sandbox and policy bind its subagents, also where the config would let the
/// call run.
#[test]
fn a_read_only_thread_has_read_only_subagents() {
    let write =
        json!({"tool_calls": [{"name": "Write", "arguments": {"path": "w.txt", "content": "x"}}]});
    let mut s = Server::start(
        vec![
            ("write-it", vec![write, says("could not")]),
            (
                "begin",
                vec![
                    json!({"tool_calls": [agent("write-it", "Write it")]}),
                    says("waiting"),
                    says("done"),
                ],
            ),
        ],
        json!({"sandbox": "read-only", "approvalPolicy": "never"}),
    );
    let config = json!({"active_mode": "build", "modes": {"build": {"auto_allow": ["Write"]}}});
    fs::write(
        s._root.path().join("home/.hoocode/hoo-config.json"),
        config.to_string(),
    )
    .unwrap();
    s.turn("begin");
    assert_eq!(s.completed()["status"], "completed");
    assert!(
        !s.work.join("w.txt").exists(),
        "a read-only thread wrote a file"
    );
    assert!(!s.seen.iter().any(|v| v["method"]
        .as_str()
        .is_some_and(|m| m.ends_with("/requestApproval"))));
}
