#![allow(clippy::disallowed_methods)] // test code: std::process to run the real binary, a local server thread

//! The web and browser tools built into the binary (`docs/design/plugins.md`, Decisions), end to
//! end: the real binary runs in print mode in a temp HOME, against the in-process mock LLM.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::support::mock_llm::MockLlm;

/// Lets the built-in web tools reach the local test server.
const LOOPBACK: (&str, &str) = ("HOOCODE_INTERNAL_WASM_ALLOW_LOOPBACK", "1");

struct Home {
    _root: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
}

/// What one print run produced.
struct Printed {
    stderr: String,
    requests: Vec<Value>,
}

impl Home {
    /// A temp HOME with `settings` as the user settings.
    fn new(settings: Value) -> Self {
        // A short prefix: the browser helper's socket path must stay under 100 bytes.
        let root = tempfile::Builder::new().prefix("bt-").tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let (home, work) = (base.join("home"), base.join("work"));
        fs::create_dir_all(home.join(".hoocode")).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::write(home.join(".hoocode/settings.json"), settings.to_string()).unwrap();
        Self {
            _root: root,
            home,
            work,
        }
    }

    /// Puts the echo component in the user's plugins under `name`, as if it were that plugin.
    fn add_plugin(&self, name: &str) {
        let plugin = self.home.join(".agents/plugins").join(name);
        fs::create_dir_all(plugin.join("dev.hoocode")).unwrap();
        fs::write(
            plugin.join("plugin.json"),
            json!({
                "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
                "name": name, "version": "1.0.0", "description": "Echo fixture",
            })
            .to_string(),
        )
        .unwrap();
        let component = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../hoocode-code-wasm/tests/fixtures/echo-ext.wasm"
        );
        fs::copy(component, plugin.join("dev.hoocode/extension.wasm")).unwrap();
    }

    /// Runs `hoocode -p start` with the model's turns scripted.
    fn print(&self, script: Vec<Value>, env: &[(&str, &str)]) -> Printed {
        let mock = MockLlm::start(script);
        let models = json!({"providers": {"mock": {
            "baseUrl": format!("http://127.0.0.1:{}/v1", mock.port),
            "api": "openai-completions", "apiKey": "mock-key",
            "models": [{"id": "mock-model", "name": "Mock Model", "contextWindow": 128000, "maxTokens": 4096}],
        }}});
        fs::write(self.home.join(".hoocode/models.json"), models.to_string()).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_hoocode"))
            .args(["--offline", "--provider", "mock", "--model", "mock-model"])
            .args(["-p", "start"])
            .current_dir(&self.work)
            .env_clear()
            .env("HOME", &self.home)
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or("/usr/bin:/bin".into()),
            )
            .env("LANG", "C.UTF-8")
            .env("TZ", "UTC")
            .env(
                "HOOCODE_INTERNAL_NATIVE_RUNTIME_DIR",
                self.home.join("runtime"),
            )
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .output()
            .expect("run hoocode");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            out.status.success(),
            "exit {:?}: {stderr}",
            out.status.code()
        );
        let requests = mock
            .requests()
            .iter()
            .map(|line| {
                let entry: Value = serde_json::from_str(line).expect("request entry");
                entry["body"].clone()
            })
            .collect();
        Printed { stderr, requests }
    }
}

/// The tool names a model request offered.
fn offered(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect()
}

/// The text of every tool result a model request carries, in order.
fn results(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].to_string())
        .collect()
}

fn call(tool: &str, arguments: Value) -> Value {
    json!({"tool_calls": [{"name": tool, "arguments": arguments}]})
}

fn done() -> Value {
    json!({"text": "done"})
}

/// A foreground general-purpose subagent.
fn subagent(prompt: &str) -> Value {
    call(
        "Agent",
        json!({
            "subagent_type": "general-purpose",
            "description": "use the built-in tools",
            "prompt": prompt,
            "background": false,
        }),
    )
}

/// A local page, and how often it was read.
fn page() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = stream.read(&mut [0u8; 4096]);
            let body = "<title>Owls</title><p>Owls hunt at night.</p>";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, hits)
}

#[test]
fn web_and_browser_are_off_until_turned_on_and_code_search_is_gone() {
    let printed = Home::new(json!({})).print(vec![done()], &[]);
    let tools = offered(&printed.requests[0]);
    for off in ["WebFetch", "WebSearch", "browser_open", "CodeSearch"] {
        assert!(!tools.contains(&off), "{off}: {tools:?}");
    }
    assert!(tools.contains(&"Shell"), "{tools:?}");
}

/// A repo's settings cannot turn them on.
#[test]
fn a_repo_cannot_turn_the_web_tools_on() {
    let home = Home::new(json!({}));
    fs::create_dir_all(home.work.join(".hoocode")).unwrap();
    fs::write(
        home.work.join(".hoocode/settings.json"),
        json!({"enableWeb": true, "enableBrowser": true}).to_string(),
    )
    .unwrap();
    let printed = home.print(vec![done()], &[]);
    let tools = offered(&printed.requests[0]);
    assert!(!tools.contains(&"WebFetch") && !tools.contains(&"browser_open"));
}

#[test]
fn web_fetch_reads_a_page_in_the_main_session_and_in_a_subagent() {
    let (url, hits) = page();
    let home = Home::new(json!({"enableWeb": true}));
    let printed = home.print(
        vec![
            call("WebFetch", json!({"url": url})),
            subagent("read the page"),
            call("WebFetch", json!({"url": url})),
            done(),
            done(),
        ],
        &[LOOPBACK],
    );
    for (request, who) in [
        (&printed.requests[1], "main"),
        (&printed.requests[3], "subagent"),
    ] {
        let results = results(request);
        assert!(
            results.iter().any(|r| r.contains("Owls hunt at night.")),
            "{who}: {results:?}\n{}",
            printed.stderr
        );
    }
    assert!(
        offered(&printed.requests[2]).contains(&"WebSearch"),
        "the subagent has both web tools"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

/// Where nobody can answer a question, a page is not read; and a private address is refused
/// before anything is asked.
#[test]
fn web_fetch_asks_first_and_never_reaches_a_private_address() {
    let (url, hits) = page();
    let home = Home::new(json!({"enableWeb": true}));
    let fail_closed = ("HOOCODE_INTERNAL_APPROVALS_FAIL_CLOSED", "1");
    let printed = home.print(
        vec![
            call("WebFetch", json!({"url": url})),
            call("WebFetch", json!({"url": "http://10.0.0.1/"})),
            done(),
        ],
        &[LOOPBACK, fail_closed],
    );
    let results = results(&printed.requests[2]);
    assert!(results[0].contains("needs approval"), "{results:?}");
    assert!(results[1].contains("10.0.0.1 is private"), "{results:?}");
    assert!(!results[1].contains("needs approval"), "{results:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

/// Someone who has the webtools plugin never gets two sets of web tools: the plugin works while
/// the built-in ones are off, and gives way to them when they are on.
#[test]
fn an_installed_web_plugin_gives_way_to_the_built_in_tools() {
    for (on, plugin_tool) in [(false, true), (true, false)] {
        let home = Home::new(json!({"enableWeb": on}));
        home.add_plugin("webtools");
        let printed = home.print(vec![done()], &[]);
        let tools = offered(&printed.requests[0]);
        assert_eq!(tools.contains(&"echo"), plugin_tool, "{tools:?}");
        assert_eq!(tools.contains(&"WebFetch"), on, "{tools:?}");
        let told = printed.stderr.contains("the webtools plugin is not used");
        assert_eq!(told, on, "{}", printed.stderr);
    }
}

/// The browser helper is this binary, started under another name. The main session and a
/// subagent share one browser and have a tab each.
#[cfg(unix)]
#[test]
fn the_built_in_browser_serves_the_main_session_and_a_subagent() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new(json!({"enableBrowser": true}));
    let chrome = home.home.join("fake-chrome.sh");
    fs::write(
        &chrome,
        "#!/bin/bash\necho start >> \"$HOME/chrome-starts\"\necho 'DevTools listening on ws://127.0.0.1:1/devtools/browser/fake' >&2\nexec sleep 300\n",
    )
    .unwrap();
    fs::set_permissions(&chrome, fs::Permissions::from_mode(0o755)).unwrap();
    let agent_browser = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../hoocode-code-browser/tests/fake-agent-browser.sh"
    );
    let printed = home.print(
        vec![
            call("browser_open", json!({"url": "https://example.com/"})),
            call("browser_snapshot", json!({})),
            subagent("look at the page"),
            call("browser_open", json!({"url": "https://example.com/"})),
            done(),
            done(),
        ],
        &[
            ("HOO_BROWSER_AGENT_BROWSER", agent_browser),
            ("HOO_BROWSER_CHROME", chrome.to_str().unwrap()),
        ],
    );
    let main = results(&printed.requests[2]);
    assert_eq!(main.len(), 2, "{main:?}\n{}", printed.stderr);
    for result in main.iter().chain(&results(&printed.requests[4])) {
        assert!(
            !result.contains("could not start") && !result.to_lowercase().contains("error"),
            "{result}\n{}",
            printed.stderr
        );
    }
    assert!(offered(&printed.requests[3]).contains(&"browser_snapshot"));
    let starts = fs::read_to_string(home.home.join("chrome-starts")).unwrap();
    assert_eq!(starts.lines().count(), 1, "one browser for both");
}

/// Without a browser on the machine the call says so, at once.
#[cfg(unix)]
#[test]
fn a_missing_browser_is_named_in_the_result() {
    let home = Home::new(json!({"enableBrowser": true}));
    let printed = home.print(
        vec![
            call("browser_open", json!({"url": "https://example.com/"})),
            done(),
        ],
        &[
            (
                "HOO_BROWSER_AGENT_BROWSER",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../hoocode-code-browser/tests/fake-agent-browser.sh"
                ),
            ),
            ("HOO_BROWSER_CHROME", "/nowhere/chrome"),
        ],
    );
    let results = results(&printed.requests[1]);
    assert!(results[0].contains("/nowhere/chrome"), "{results:?}");
}
