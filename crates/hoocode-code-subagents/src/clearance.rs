//! Clearance relay between a subagent child and the process that started it.
//!
//! A subagent runs as `hoocode --mode json --task-id <id>` with no screen, so
//! it cannot ask for approval itself. When its permission gate needs a human,
//! it asks its parent instead, over the pipes it already has:
//!
//! - child stdout: `{"type":"clearance_request","id":7,"tool":"Shell","origin":{"kind":"builtIn"},
//!   "input":{..}}`, plus `"via":"<subagent chain>"` when the call came from a deeper subagent
//!   the child is relaying for, `"run"` with that subagent's run id, `"task"` with what it works
//!   on, `"page"` with the web page a browser call acts on, and `"check":true` when the child's
//!   own rules let the call run and only the parent's may not;
//! - child stdin: `{"type":"clearance_response","id":7,"allow":false,"reason":".."}`;
//! - child stdout: `{"type":"clearance_withdrawn","id":7}` when nobody waits for the answer any
//!   more (the deeper subagent ended), so the question leaves the person's screen too.
//!
//! The parent's own gate decides (its config rules, its session grants, its
//! card), so an `always` answered once covers every subagent. Everything that
//! can go wrong is a denial: no UI in the parent, a closed pipe, a cancelled
//! task. A child that is itself a parent relays upward the same way, so a
//! grandchild's request reaches the screen through every level.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hoocode_code_permissions::{mutation_path, ClearanceRelay, EnsureHelperAnswer, RelayRequest};
use serde_json::{json, Value};

/// `type` of the child's request line.
pub const REQUEST_TYPE: &str = "clearance_request";
/// `type` of the parent's answer line.
pub const RESPONSE_TYPE: &str = "clearance_response";
/// `type` of the child's line that takes a request back.
pub const WITHDRAWN_TYPE: &str = "clearance_withdrawn";
/// `type` of a child's EnsureHelper request line (spec D5): the child asks
/// its parent for the socket path of a shared tier C helper.
pub const ENSURE_REQUEST_TYPE: &str = "native_ensure_helper";
/// `type` of the parent's EnsureHelper answer line.
pub const ENSURE_RESPONSE_TYPE: &str = "native_ensure_helper_response";

/// Why a call is denied when the parent has nobody to ask.
pub const NO_UI_REASON: &str =
    "Tool needs approval, but the session that started this subagent has no UI to ask. Add the tool to auto_allow for the mode in hoo-config.json to allow it.";
/// Why a call is denied when the parent's end of the pipe is gone.
const PARENT_GONE: &str = "Tool needs approval, but the parent hoocode is no longer reachable.";
/// Why a call is denied when the task ended while it waited.
pub const CANCELLED_REASON: &str = "The subagent ended before the call was answered.";
/// Why a call too large to relay is denied.
const TOO_LARGE: &str =
    "This call needs approval and is too large to ask about. Split it into smaller calls.";
/// A request line larger than this is denied rather than relayed.
const MAX_REQUEST_LINE: usize = 4 * 1024 * 1024;
/// A file tool's request line larger than this names the file only.
const LARGE_REQUEST_LINE: usize = 256 * 1024;
/// How often a waiting request checks whether it was cancelled.
const POLL: Duration = Duration::from_millis(250);

/// The child's request line (without the newline). `origin` is where the tool comes from; the
/// parent gates on it, never on the name. The session and the call that started the subagent
/// stay out: they are the child's own, and the parent knows which of its own they came from.
pub fn request_line(id: u64, request: &RelayRequest) -> String {
    let mut line = json!({
        "type": REQUEST_TYPE, "id": id, "tool": request.tool,
        "origin": serde_json::to_value(&request.origin).unwrap_or(Value::Null),
        "input": request.input,
    });
    if let Some(map) = line.as_object_mut() {
        for (key, value) in [
            ("via", &request.via),
            ("run", &request.run),
            ("task", &request.task),
            ("page", &request.page),
        ] {
            if let Some(value) = value {
                map.insert(key.into(), Value::String(value.clone()));
            }
        }
        if request.check {
            map.insert("check".into(), Value::Bool(true));
        }
    }
    line.to_string()
}

/// The child's line that takes request `id` back.
pub fn withdrawn_line(id: u64) -> String {
    json!({"type": WITHDRAWN_TYPE, "id": id}).to_string()
}

/// A child's EnsureHelper request line for `plugin` (spec D5): the parent
/// ensures its own connection, registers the child, and answers with the
/// helper's socket path.
pub fn ensure_request_line(id: u64, plugin: &str) -> String {
    json!({"type": ENSURE_REQUEST_TYPE, "id": id, "plugin": plugin}).to_string()
}

/// The parent's EnsureHelper answer for `id`: `Ok(socket)` is the helper's
/// socket path, `Err(error)` is why the child cannot use the helper.
/// Kept for readers that only need the socket: the binary travels in
/// [`ensure_response_line_full`].
pub fn ensure_response_line(id: u64, result: &Result<String, String>) -> String {
    let full: Result<(String, Option<String>), String> = match result {
        Ok(socket) => Ok((socket.clone(), None)),
        Err(error) => Err(error.clone()),
    };
    ensure_response_line_full(id, &full)
}

/// The parent's EnsureHelper answer for `id`, with the helper's resolved
/// executable: `Ok((socket, exe))` is the socket path plus the binary the
/// parent started (so the child's Shell env gets `HOOCODE_HELPER_BIN_*`).
/// `exe` is optional on the wire: an old parent answers without it, and an
/// old child reads only the socket.
pub fn ensure_response_line_full(id: u64, result: &EnsureHelperAnswer) -> String {
    match result {
        Ok((socket, exe)) => {
            let mut answer = json!({"type": ENSURE_RESPONSE_TYPE, "id": id, "socket": socket});
            if let (Some(exe), Some(map)) = (exe, answer.as_object_mut()) {
                map.insert("exe".into(), Value::String(exe.clone()));
            }
            answer.to_string()
        }
        Err(error) => json!({"type": ENSURE_RESPONSE_TYPE, "id": id, "error": error}).to_string(),
    }
}

/// Read one EnsureHelper answer line: the id and either the socket path plus
/// the helper's executable (missing when an old parent answered) or the
/// error. `None` when the line is not one.
pub fn parse_ensure_response(line: &str) -> Option<(u64, EnsureHelperAnswer)> {
    let Value::Object(map) = serde_json::from_str::<Value>(line.trim()).ok()? else {
        return None;
    };
    if map.get("type").and_then(Value::as_str) != Some(ENSURE_RESPONSE_TYPE) {
        return None;
    }
    let id = map.get("id").and_then(Value::as_u64)?;
    if let Some(socket) = map.get("socket").and_then(Value::as_str) {
        let exe = map.get("exe").and_then(Value::as_str).map(str::to_owned);
        return Some((id, Ok((socket.to_owned(), exe))));
    }
    let error = map
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("the parent denied the helper")
        .to_owned();
    Some((id, Err(error)))
}

/// The parent's answer line (without the newline). `verdict` is the gate's
/// own shape: `None` allows, `Some(reason)` denies.
pub fn response_line(id: u64, verdict: &Option<String>) -> String {
    match verdict {
        None => json!({"type": RESPONSE_TYPE, "id": id, "allow": true}),
        Some(reason) => {
            json!({"type": RESPONSE_TYPE, "id": id, "allow": false, "reason": reason})
        }
    }
    .to_string()
}

/// The id and verdict of an answer line. `None` for any other line.
pub fn parse_response(line: &str) -> Option<(u64, Option<String>)> {
    let Value::Object(map) = serde_json::from_str::<Value>(line.trim()).ok()? else {
        return None;
    };
    if map.get("type").and_then(Value::as_str) != Some(RESPONSE_TYPE) {
        return None;
    }
    let id = map.get("id").and_then(Value::as_u64)?;
    // Anything but an explicit allow is a denial.
    let verdict = match map.get("allow").and_then(Value::as_bool) {
        Some(true) => None,
        _ => Some(
            map.get("reason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.trim().is_empty())
                .unwrap_or("Denied by permission gate")
                .to_string(),
        ),
    };
    Some((id, verdict))
}

/// How long this process has waited for a person, which its time limit leaves out.
pub fn own_wait() -> &'static Arc<WaitClock> {
    static OWN: LazyLock<Arc<WaitClock>> = LazyLock::new(Arc::default);
    &OWN
}

/// Time spent waiting for a person. Waits that overlap count once.
#[derive(Debug, Default)]
pub struct WaitClock {
    state: Mutex<Waits>,
}

#[derive(Debug, Default)]
struct Waits {
    open: usize,
    since: Option<Instant>,
    before: Duration,
}

impl WaitClock {
    fn state(&self) -> MutexGuard<'_, Waits> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A wait begins. It lasts until the guard is dropped.
    pub fn begin(self: &Arc<Self>) -> Waiting {
        let mut state = self.state();
        state.open += 1;
        state.since.get_or_insert_with(Instant::now);
        Waiting(self.clone())
    }

    /// Everything waited so far, an open wait included.
    pub fn total(&self) -> Duration {
        let state = self.state();
        state.before + state.since.map_or(Duration::ZERO, |since| since.elapsed())
    }
}

/// One open wait of a [`WaitClock`].
pub struct Waiting(Arc<WaitClock>);

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.open = state.open.saturating_sub(1);
        if state.open == 0 {
            if let Some(since) = state.since.take() {
                state.before += since.elapsed();
            }
        }
    }
}

#[derive(Default)]
struct RelayState {
    /// Requests waiting for an answer, by id.
    pending: HashMap<u64, Sender<Option<String>>>,
    /// EnsureHelper answers the child waits for (spec D5), by request id.
    /// The answer is the socket path plus the helper's executable, which is
    /// missing when an old parent answered.
    ensure_pending: HashMap<u64, Sender<EnsureHelperAnswer>>,
    /// The parent's stdin ended: nothing will be answered any more.
    closed: bool,
}

/// The child's end of the relay: asks the parent over stdout, hears the answer
/// on stdin. One per process, shared by its gate and (for grandchildren) its
/// subagent pool.
pub struct ChildRelay {
    out: Mutex<Box<dyn Write + Send>>,
    state: Mutex<RelayState>,
    next: AtomicU64,
    /// How often a waiting request writes `{"ping":true}`, so a child parked on
    /// a human still counts as alive.
    ping_every: Duration,
}

impl ChildRelay {
    /// A relay writing to `out`. Call [`serve`](Self::serve) to hear answers.
    pub fn new(out: Box<dyn Write + Send>, ping_every: Duration) -> Arc<Self> {
        Arc::new(Self {
            out: Mutex::new(out),
            state: Mutex::new(RelayState::default()),
            next: AtomicU64::new(1),
            ping_every,
        })
    }

    fn state(&self) -> MutexGuard<'_, RelayState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads answers from `input` on a thread of its own. When `input` ends
    /// (the parent closed it or died) every waiting request, and every later
    /// one, is denied.
    pub fn serve(self: &Arc<Self>, input: impl BufRead + Send + 'static) {
        let relay = self.clone();
        let started = hoocode_runtime::spawn_named_thread("hoocode-clearance-in", move || {
            for line in input.lines() {
                let Ok(line) = line else { break };
                relay.route(&line);
            }
            relay.close();
        });
        if started.is_err() {
            // No reader: nothing can ever be answered.
            self.close();
        }
    }

    /// Hands one answer line to the request waiting for it: a clearance
    /// answer to its clearance request, an EnsureHelper answer to its
    /// EnsureHelper request. Anything else is not for the relay.
    fn route(&self, line: &str) {
        if let Some((id, verdict)) = parse_response(line) {
            if let Some(waiting) = self.state().pending.remove(&id) {
                let _ = waiting.send(verdict);
            }
            return;
        }
        if let Some((run, request)) = crate::run_request::parse_request(line) {
            crate::run_request::send(&run, request);
            return;
        }
        if let Some((id, result)) = parse_ensure_response(line) {
            if let Some(waiting) = self.state().ensure_pending.remove(&id) {
                let _ = waiting.send(result);
            }
        }
    }

    /// The input ended: deny everything waiting, now and later.
    fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        for (_, waiting) in state.pending.drain() {
            let _ = waiting.send(Some(PARENT_GONE.to_string()));
        }
        for (_, waiting) in state.ensure_pending.drain() {
            let _ = waiting.send(Err(PARENT_GONE.to_string()));
        }
    }

    /// One whole line in one write, so it cannot interleave with the lines the
    /// run loop writes to the same stdout from another thread.
    fn write_line(&self, line: &str) -> bool {
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        out.write_all(format!("{line}\n").as_bytes())
            .and_then(|()| out.flush())
            .is_ok()
    }
}

impl ChildRelay {
    /// Ask the parent for the socket path of the shared tier C helper
    /// `plugin` (spec D5): the parent ensures its own connection, registers
    /// this agent, and answers with the socket path plus the helper's
    /// executable (missing when an old parent answers). `Err` when the
    /// parent denies or is gone.
    pub fn ask_ensure(&self, plugin: &str) -> EnsureHelperAnswer {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        {
            let mut state = self.state();
            if state.closed {
                return Err(PARENT_GONE.to_string());
            }
            state.ensure_pending.insert(id, tx);
        }
        if !self.write_line(&ensure_request_line(id, plugin)) {
            self.state().ensure_pending.remove(&id);
            return Err(PARENT_GONE.to_string());
        }
        // The same wait as `ask`: ping while nothing arrives (liveness),
        // and an error when the input ends (the parent is gone).
        let mut last_ping = Instant::now();
        loop {
            match rx.recv_timeout(POLL) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Disconnected) => return Err(PARENT_GONE.to_string()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let pinged = last_ping.elapsed() >= self.ping_every;
            if pinged && !self.write_line(r#"{"ping":true}"#) {
                self.state().ensure_pending.remove(&id);
                return Err(PARENT_GONE.to_string());
            }
            if pinged {
                last_ping = Instant::now();
            }
        }
    }
}

impl ClearanceRelay for ChildRelay {
    fn ask_ensure(&self, plugin: &str) -> EnsureHelperAnswer {
        ChildRelay::ask_ensure(self, plugin)
    }

    fn can_ensure(&self) -> bool {
        // This relay is the parent channel: EnsureHelper goes up it.
        true
    }

    fn ask(&self, request: &RelayRequest) -> Option<String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = channel();
        {
            let mut state = self.state();
            if state.closed {
                return Some(PARENT_GONE.to_string());
            }
            state.pending.insert(id, reply);
        }
        let mut line = request_line(id, request);
        // A file tool is asked about by its path: a large file's text stays here.
        if let (true, "Write" | "Edit", Some(path)) = (
            line.len() > LARGE_REQUEST_LINE,
            request.tool.as_str(),
            mutation_path(&request.input),
        ) {
            let input = json!({"path": path});
            line = request_line(
                id,
                &RelayRequest {
                    input,
                    ..request.clone()
                },
            );
        }
        if line.len() > MAX_REQUEST_LINE {
            self.state().pending.remove(&id);
            return Some(TOO_LARGE.to_string());
        }
        // The run's time limit stands still while it waits for a person.
        let _waiting = own_wait().begin();
        if !self.write_line(&line) {
            self.state().pending.remove(&id);
            return Some(PARENT_GONE.to_string());
        }
        let mut last_ping = Instant::now();
        loop {
            match answer.recv_timeout(POLL) {
                Ok(verdict) => return verdict,
                Err(RecvTimeoutError::Disconnected) => return Some(PARENT_GONE.to_string()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let gone = request.cancelled.load(Ordering::SeqCst);
            let pinged = last_ping.elapsed() >= self.ping_every;
            if gone || (pinged && !self.write_line(r#"{"ping":true}"#)) {
                self.state().pending.remove(&id);
                if gone {
                    self.write_line(&withdrawn_line(id));
                }
                return Some(if gone { CANCELLED_REASON } else { PARENT_GONE }.to_string());
            }
            if pinged {
                last_ping = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_that_overlap_count_once() {
        let clock = Arc::new(WaitClock::default());
        assert_eq!(clock.total(), Duration::ZERO);
        let started = Instant::now();
        let (one, two) = (clock.begin(), clock.begin());
        std::thread::sleep(Duration::from_millis(30));
        drop(one);
        assert!(clock.total() >= Duration::from_millis(30));
        drop(two);
        let waited = clock.total();
        assert!(waited <= started.elapsed(), "two waits were added up");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            clock.total(),
            waited,
            "the clock ran on with nobody waiting"
        );
    }

    /// The child relay is the parent channel: EnsureHelper goes up it.
    #[test]
    fn child_relay_can_ensure() {
        let relay = ChildRelay::new(Box::new(std::io::sink()), Duration::from_millis(50));
        assert!(
            ClearanceRelay::can_ensure(&*relay),
            "a child's relay answers EnsureHelper"
        );
    }
}
