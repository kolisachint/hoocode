//! Reaching a run that is not this process's own.
//!
//! The person's screen shows agents at every level ([`crate::live_tree`]), but
//! only the process that started a run holds its child. A request names the
//! run and goes down the pipes the clearance answers use: each process acts on
//! it when the run is its own, and passes it to its children when it is not.
//!
//! - child stdin: `{"type":"run_request","run":"dispatch-…","do":"stop"}`, or
//!   `"watch"` / `"unwatch"`;
//! - child stdout, for a watched run: `{"type":"run_event","run":"…","event":{..}}`,
//!   one line for each event of that run. Without a watch nothing of a deeper
//!   run's text crosses the pipes, so an unseen tree costs only its rows.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, MutexGuard};

use serde_json::{json, Value};

/// `type` of the parent's request line.
pub const REQUEST_TYPE: &str = "run_request";
/// `type` of a child's line for an event of a watched run.
pub const EVENT_TYPE: &str = "run_event";

/// What to do with the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunRequest {
    Stop,
    /// Send its events up.
    Watch,
    Unwatch,
}

impl RunRequest {
    fn word(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Watch => "watch",
            Self::Unwatch => "unwatch",
        }
    }
}

pub fn request_line(run_id: &str, request: RunRequest) -> String {
    json!({"type": REQUEST_TYPE, "run": run_id, "do": request.word()}).to_string()
}

/// The run and the request of a line. `None` for any other line.
pub fn parse_request(line: &str) -> Option<(String, RunRequest)> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("type").and_then(Value::as_str) != Some(REQUEST_TYPE) {
        return None;
    }
    let run = value.get("run").and_then(Value::as_str)?;
    let request = [RunRequest::Stop, RunRequest::Watch, RunRequest::Unwatch]
        .into_iter()
        .find(|r| value.get("do").and_then(Value::as_str) == Some(r.word()))?;
    (!run.is_empty()).then(|| (run.to_string(), request))
}

pub fn event_line(run_id: &str, event: &Value) -> Value {
    json!({"type": EVENT_TYPE, "run": run_id, "event": event})
}

/// The run and the event of a child's `run_event` line, already parsed.
pub fn read_event(line: &Value) -> Option<(String, Value)> {
    if line.get("type").and_then(Value::as_str) != Some(EVENT_TYPE) {
        return None;
    }
    let run = line.get("run").and_then(Value::as_str)?;
    Some((run.to_string(), line.get("event")?.clone()))
}

/// The runs whose events this process sends up.
static WATCHED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn watched() -> MutexGuard<'static, HashSet<String>> {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the person looks into `run_id` from a process above this one.
pub fn is_watched(run_id: &str) -> bool {
    watched().contains(run_id)
}

/// Acts on a request, here or further down. `false` when no process that is
/// still running could hold the run.
pub fn send(run_id: &str, request: RunRequest) -> bool {
    match request {
        RunRequest::Watch => {
            watched().insert(run_id.to_string());
        }
        RunRequest::Unwatch => {
            watched().remove(run_id);
        }
        RunRequest::Stop => {}
    }
    let Some(pool) = crate::instance::peek_subagent_pool() else {
        return false;
    };
    if pool.is_live(run_id) {
        return request != RunRequest::Stop || pool.cancel(run_id);
    }
    pool.tell_children(&request_line(run_id, request))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reads_back_as_it_was_written() {
        for request in [RunRequest::Stop, RunRequest::Watch, RunRequest::Unwatch] {
            assert_eq!(
                parse_request(&request_line("run-1", request)),
                Some(("run-1".to_string(), request))
            );
        }
        assert_eq!(
            parse_request(r#"{"type":"clearance_response","id":1}"#),
            None
        );
        assert_eq!(
            parse_request(r#"{"type":"run_request","run":"","do":"stop"}"#),
            None
        );
    }

    #[test]
    fn an_event_keeps_its_run() {
        let event = json!({"type": "turn_end"});
        assert_eq!(
            read_event(&event_line("run-2", &event)),
            Some(("run-2".to_string(), event.clone()))
        );
        assert_eq!(read_event(&event), None);
    }
}
