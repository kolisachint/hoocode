#![allow(clippy::disallowed_methods)] // test code: std::process and threads to drive the real binary

//! The `Image` tool end to end. The chat model is the in-process mock LLM (`support::mock_llm`);
//! the image model is a scripted OpenAI Responses endpoint in this file, so no real provider or
//! image is ever touched. Covers an allowed call (file in `images/`, the model is told, no base64
//! in the session or a later chat request), a refused one without `auto_allow`, a friendly error
//! for a bad call, and print mode and a subagent, where the image is ready before the run ends.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::support::mock_llm::MockLlm;

/// A 1x1 PNG. The tool reads its size from the bytes, so it must be a real image.
const PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// A scripted Responses endpoint: every POST gets the same SSE script, and its body is recorded.
struct ImageMock {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
}

impl ImageMock {
    fn start(events: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind image mock");
        let port = listener.local_addr().expect("addr").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, events) = (log.clone(), events.clone());
                thread::spawn(move || {
                    let _ = serve(stream, &log, &events);
                });
            }
        });
        Self { port, requests }
    }
}

fn serve(stream: TcpStream, log: &Mutex<Vec<String>>, events: &[Value]) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut out = stream;
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            break;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut raw = vec![0u8; length];
    reader.read_exact(&mut raw)?;
    log.lock()
        .expect("log")
        .push(String::from_utf8_lossy(&raw).into_owned());
    write!(
        out,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )?;
    for event in events {
        let kind = event["type"].as_str().unwrap_or_default();
        let data = format!("event: {kind}\ndata: {event}\n\n");
        write!(out, "{:x}\r\n{data}\r\n", data.len())?;
    }
    write!(out, "0\r\n\r\n")?;
    out.flush()
}

/// The SSE events of a finished image call: the item carries the image, then the response ends.
fn image_events() -> Vec<Value> {
    vec![
        json!({"type": "response.created", "response": {"id": "resp_img", "status": "in_progress"}}),
        json!({"type": "response.output_item.done", "item": {
            "type": "image_generation_call", "id": "ig_1", "status": "completed",
            "result": PNG_B64, "output_format": "png", "size": "1024x1024",
        }}),
        json!({"type": "response.completed", "response": {"id": "resp_img", "status": "completed",
            "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}}}),
    ]
}

/// The chat model's tool call for `Image`.
fn image_call(args: Value) -> Value {
    json!({"tool_calls": [{"id": "call_img", "name": "Image", "arguments": args}]})
}

fn write_config(home: &Path, chat: &MockLlm, images: &ImageMock, auto_allow: bool) {
    let models = json!({"providers": {
        "mock": {
            "baseUrl": format!("http://127.0.0.1:{}/v1", chat.port),
            "api": "openai-completions", "apiKey": "mock-key",
            "models": [{"id": "mock-model", "name": "Mock Model", "contextWindow": 128000, "maxTokens": 4096}],
        },
        "opencode-go": {
            "baseUrl": format!("http://127.0.0.1:{}/v1", images.port),
            "api": "openai-responses", "apiKey": "mock-key",
            "models": [{"id": "gpt-5.6-luna", "name": "Image Mock", "contextWindow": 128000, "maxTokens": 4096}],
        },
    }});
    fs::write(home.join(".hoocode/models.json"), models.to_string()).unwrap();
    // The image model is the only scope entry: not a chat model, and an `only` list means all
    // chat models.
    let settings = json!({
        "enableImage": true,
        "scopedModels": [{"model": "opencode-go/gpt-5.6-luna", "image": "only"}],
    });
    fs::write(home.join(".hoocode/settings.json"), settings.to_string()).unwrap();
    if auto_allow {
        let config = json!({"active_mode": "build", "modes": {"build": {"auto_allow": ["Image"]}}});
        fs::write(home.join(".hoocode/hoo-config.json"), config.to_string()).unwrap();
    }
}

fn path_env() -> String {
    std::env::var("PATH").unwrap_or("/usr/bin:/bin".into())
}

/// A `--mode rpc` process: commands on stdin, events on stdout.
struct Rpc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Arc<Mutex<Vec<String>>>,
    chat: MockLlm,
    images: ImageMock,
    home: PathBuf,
    stderr_path: PathBuf,
    _root: tempfile::TempDir,
}

impl Rpc {
    fn start(auto_allow: bool, chat_script: Vec<Value>) -> Self {
        let root = tempfile::Builder::new()
            .prefix("image-tool-rpc-")
            .tempdir()
            .unwrap();
        let base = root.path().canonicalize().unwrap();
        let (home, work) = (base.join("home"), base.join("work"));
        fs::create_dir_all(home.join(".hoocode")).unwrap();
        fs::create_dir_all(&work).unwrap();
        let chat = MockLlm::start(chat_script);
        let images = ImageMock::start(image_events());
        write_config(&home, &chat, &images, auto_allow);
        let stderr_path = base.join("stderr.txt");
        let mut child = Command::new(env!("CARGO_BIN_EXE_hoocode"))
            .args([
                "--offline",
                "--provider",
                "mock",
                "--model",
                "mock-model",
                "--mode",
                "rpc",
            ])
            .current_dir(&work)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", path_env())
            .env("LANG", "C.UTF-8")
            .env("TZ", "UTC")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(fs::File::create(&stderr_path).unwrap()))
            .spawn()
            .expect("run hoocode");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                sink.lock().expect("lines").push(line);
            }
        });
        Self {
            child,
            stdin,
            lines,
            chat,
            images,
            home,
            stderr_path,
            _root: root,
        }
    }

    fn send(&mut self, command: Value) {
        let pipe = self.stdin.as_mut().expect("stdin open");
        writeln!(pipe, "{command}").unwrap();
        pipe.flush().unwrap();
    }

    fn prompt(&mut self, id: &str, message: &str) {
        self.send(json!({"id": id, "type": "prompt", "message": message}));
    }

    fn agent_ends(&self) -> usize {
        self.lines
            .lock()
            .expect("lines")
            .iter()
            .filter(|l| l.contains("\"type\":\"agent_end\""))
            .count()
    }

    fn wait_for_agent_ends(&self, count: usize, timeout: Duration) -> bool {
        wait_until(timeout, || self.agent_ends() >= count)
    }

    /// What the process has said so far, for a failure message.
    fn transcript(&self) -> String {
        let out = self.lines.lock().expect("lines").join("\n");
        format!("stdout:\n{out}\nstderr:\n{}", self.stderr())
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    /// Ends the session (stdin EOF) and waits for the process.
    fn finish(mut self) -> RpcEnd {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                break Some(status);
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                break None;
            }
            thread::sleep(Duration::from_millis(50));
        };
        RpcEnd {
            exit_ok: status.is_some_and(|s| s.success()),
            stderr: fs::read_to_string(&self.stderr_path).unwrap_or_default(),
            home: self.home.clone(),
            chat: self.chat.requests(),
            images: self.images.requests.lock().expect("log").clone(),
            _root: self._root,
        }
    }
}

/// What is left of a finished rpc run.
struct RpcEnd {
    exit_ok: bool,
    stderr: String,
    home: PathBuf,
    chat: Vec<String>,
    images: Vec<String>,
    _root: tempfile::TempDir,
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    done()
}

/// The first file called `name` under `dir`, searched depth first.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
    }
    None
}

/// The text of every session file (`.jsonl`) under `dir`.
fn session_texts(dir: &Path) -> Vec<String> {
    let mut texts = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return texts;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            texts.extend(session_texts(&path));
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            texts.push(fs::read_to_string(&path).unwrap_or_default());
        }
    }
    texts
}

#[test]
fn an_allowed_call_makes_the_image_in_the_background_and_the_model_hears_of_it() {
    let mut rpc = Rpc::start(
        true,
        vec![
            image_call(json!({"action": "create", "prompt": "a red fox"})),
            json!({"text": "queued"}),
            json!({"text": "the fox is ready"}),
        ],
    );
    rpc.prompt("p1", "make a fox");
    assert!(
        rpc.wait_for_agent_ends(1, Duration::from_secs(60)),
        "{}",
        rpc.transcript()
    );
    let file = wait_until(Duration::from_secs(60), || {
        find_file(&rpc.home, "img-1.png").is_some()
    });
    let stderr = rpc.stderr();
    assert!(file, "no images/img-1.png: {stderr}");
    // The notice reaches the model on a later call. If none came, a new prompt makes one.
    let told = wait_until(Duration::from_secs(10), || {
        rpc.chat.requests().iter().any(|r| r.contains("img-1 done"))
    });
    if !told {
        rpc.prompt("p2", "status?");
        assert!(
            rpc.wait_for_agent_ends(2, Duration::from_secs(60)),
            "{}",
            rpc.transcript()
        );
    }
    let image_file = find_file(&rpc.home, "img-1.png").expect("img-1.png");
    let bytes = fs::read(&image_file).unwrap();
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "not a PNG");
    assert!(
        image_file
            .parent()
            .is_some_and(|d| d.file_name().is_some_and(|n| n == "images")),
        "{image_file:?} is not in images/"
    );

    let end = rpc.finish();
    assert!(end.exit_ok, "{}", end.stderr);
    assert_eq!(end.images.len(), 1, "one image request: {:?}", end.images);
    assert!(end.images[0].contains("a red fox"), "{}", end.images[0]);
    assert!(
        end.chat.iter().any(|r| r.contains("img-1 done")),
        "the model was not told: {:?}",
        end.chat
    );
    assert!(
        end.chat.iter().all(|r| !r.contains(PNG_B64)),
        "base64 went to a chat request"
    );
    let sessions = session_texts(&end.home.join(".hoocode"));
    assert!(!sessions.is_empty(), "no session file");
    assert!(
        sessions.iter().all(|s| !s.contains(PNG_B64)),
        "base64 is in the session file"
    );
}

#[test]
fn without_auto_allow_rpc_refuses_and_no_image_request_is_sent() {
    let mut rpc = Rpc::start(
        false,
        vec![
            image_call(json!({"action": "create", "prompt": "a red fox"})),
            json!({"text": "ok"}),
        ],
    );
    rpc.prompt("p1", "make a fox");
    assert!(
        rpc.wait_for_agent_ends(1, Duration::from_secs(60)),
        "{}",
        rpc.transcript()
    );
    thread::sleep(Duration::from_secs(2));
    assert!(find_file(&rpc.home, "img-1.png").is_none());
    let end = rpc.finish();
    assert!(end.exit_ok, "{}", end.stderr);
    assert!(end.images.is_empty(), "an image request was sent");
}

#[test]
fn an_edit_without_a_source_gets_a_friendly_error_and_no_request() {
    let mut rpc = Rpc::start(
        true,
        vec![
            image_call(json!({"action": "edit", "prompt": "make it blue"})),
            json!({"text": "ok"}),
        ],
    );
    rpc.prompt("p1", "edit it");
    assert!(
        rpc.wait_for_agent_ends(1, Duration::from_secs(60)),
        "{}",
        rpc.transcript()
    );
    thread::sleep(Duration::from_secs(1));
    let end = rpc.finish();
    assert!(end.exit_ok, "{}", end.stderr);
    assert!(end.images.is_empty(), "an image request was sent");
    assert!(
        end.chat.iter().any(|r| r.contains("source_image")),
        "the model was not told what to fix: {:?}",
        end.chat
    );
}

/// What one `hoocode -p start` run did: its HOME, and the requests each model got.
struct Printed {
    home: PathBuf,
    chat: Vec<String>,
    images: Vec<String>,
    _root: tempfile::TempDir,
}

fn print_run(auto_allow: bool, script: Vec<Value>, edit: impl FnOnce(&mut Value)) -> Printed {
    let root = tempfile::Builder::new()
        .prefix("image-tool-print-")
        .tempdir()
        .unwrap();
    let base = root.path().canonicalize().unwrap();
    let (home, work) = (base.join("home"), base.join("work"));
    fs::create_dir_all(home.join(".hoocode")).unwrap();
    fs::create_dir_all(&work).unwrap();
    let chat = MockLlm::start(script);
    let images = ImageMock::start(image_events());
    write_config(&home, &chat, &images, auto_allow);
    let path = home.join(".hoocode/settings.json");
    let mut settings = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    edit(&mut settings);
    fs::write(&path, settings.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_hoocode"))
        .args([
            "--offline",
            "--provider",
            "mock",
            "--model",
            "mock-model",
            "-p",
            "start",
        ])
        .current_dir(&work)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", path_env())
        .env("LANG", "C.UTF-8")
        .env("TZ", "UTC")
        .stdin(Stdio::null())
        .output()
        .expect("run hoocode");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let images = images.requests.lock().expect("log").clone();
    Printed {
        home,
        chat: chat.requests(),
        images,
        _root: root,
    }
}

/// The tool names of a chat request.
fn offered(request: &str) -> Vec<String> {
    let request: Value = serde_json::from_str(request).expect("request json");
    request["body"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

/// `Image` is a core tool: print mode has it with no setting and no image model set, from the
/// login alone. The image is made in the background, and the run does not end before it is ready.
#[test]
fn print_mode_makes_an_image_with_no_setup() {
    let run = print_run(
        true,
        vec![
            image_call(json!({"action": "create", "prompt": "a red fox"})),
            json!({"text": "queued"}),
            json!({"text": "the fox is ready"}),
        ],
        |settings| *settings = json!({}),
    );
    assert!(offered(&run.chat[0]).contains(&"Image".to_owned()));
    assert_eq!(run.images.len(), 1, "{:?}", run.images);
    assert!(find_file(&run.home, "img-1.png").is_some());
    assert!(
        run.chat.iter().any(|r| r.contains("img-1 done")),
        "the model was told"
    );
}

/// A subagent has it too, and its run also waits for the image.
#[test]
fn a_subagent_makes_an_image() {
    let run = print_run(
        true,
        vec![
            json!({"tool_calls": [{"name": "Agent", "arguments": {
                "subagent_type": "general-purpose", "description": "draw a fox",
                "prompt": "draw a fox", "background": false,
                "model": "mock/mock-model",
            }}]}),
            image_call(json!({"action": "create", "prompt": "a red fox"})),
            json!({"text": "queued"}),
            json!({"text": "the fox is ready"}),
            json!({"text": "done"}),
        ],
        |_| {},
    );
    assert!(offered(&run.chat[1]).contains(&"Image".to_owned()));
    assert_eq!(run.images.len(), 1, "{:?}", run.images);
    assert!(find_file(&run.home, "img-1.png").is_some());
}

/// With nobody there to say yes, no image is made and nothing is spent. Turned off, the tool is
/// not offered at all.
#[test]
fn print_mode_needs_a_yes_and_follows_the_setting() {
    let run = print_run(
        false,
        vec![
            image_call(json!({"action": "create", "prompt": "a red fox"})),
            json!({"text": "ok"}),
        ],
        |_| {},
    );
    assert!(offered(&run.chat[0]).contains(&"Image".to_owned()));
    assert!(run.images.is_empty(), "an image request was sent");

    let run = print_run(true, vec![json!({"text": "hi"})], |settings| {
        settings["enableImage"] = json!(false);
    });
    assert!(!offered(&run.chat[0]).contains(&"Image".to_owned()));
}
