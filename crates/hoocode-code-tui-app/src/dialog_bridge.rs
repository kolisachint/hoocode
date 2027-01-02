//! How code off the UI thread asks the interactive mode something: the
//! permission gate's `select`/`notify` (the pin's `ctx.ui.select` /
//! `ctx.ui.notify`), answered by the selector dialog, and the `ask_options`
//! tool's questions (`ctx.ui.askOptions`), answered by the options pane.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::sync::{Mutex, OnceLock};

use std::time::Duration;

use hoocode_ai_types::AbortSignal;
use hoocode_code_permissions::{
    always_chosen, ApprovalChannel, ClearanceChoice, ClearanceInfo, ClearanceRelay,
    HooPermissionGate, PermissionUi, RelayRequest,
};
use hoocode_code_tools_optin::{AskOptionsHost, AskQuestion};

use crate::clearance_queue::OWN_CALL;

/// A request for the interactive mode.
pub enum DialogRequest {
    /// Show a selector; the answer (`None` = cancelled) goes back on `reply`.
    Select {
        title: String,
        options: Vec<String>,
        reply: mpsc::Sender<Option<String>>,
    },
    /// An info notification (`showStatus`).
    Notify(String),
    /// Show the options pane; one answer per question, or `None` when skipped.
    /// `chime` is set for the `ask_options` tool only (the completion chime rings
    /// when the agent asks a question), not for MCP elicitation forms.
    /// Esc skips: the reply is `None`.
    AskOptions {
        questions: Vec<AskQuestion>,
        reply: mpsc::Sender<Option<Vec<String>>>,
        chime: bool,
    },
    /// Say that something the user set up does not work, as a warning row that stays.
    Warn(String),
    /// Show the clearance card for a gated call; the answer goes back on `reply`.
    /// `id` is what [`DialogRequest::HideClearance`] withdraws it by
    /// ([`OWN_CALL`] for the main agent's calls, which are never withdrawn). A
    /// card already up keeps its place and this one waits behind it.
    Clearance {
        id: u64,
        info: Box<ClearanceInfo>,
        reply: mpsc::Sender<ClearanceChoice>,
    },
    /// The asker stopped waiting (its subagent ended): take the card down, or
    /// out of the queue, unanswered.
    HideClearance(u64),
    /// The asker's signal fired: take the options pane down unanswered.
    HideAskOptions,
}

type Sink = Box<dyn Fn(DialogRequest) -> bool + Send>;

fn sink() -> &'static Mutex<Option<Sink>> {
    static SINK: OnceLock<Mutex<Option<Sink>>> = OnceLock::new();
    SINK.get_or_init(|| Mutex::new(None))
}

/// Route requests to a running interactive mode (`None` detaches it). The
/// sink returns false when the mode is gone.
pub fn set_dialog_sink(new: Option<Sink>) {
    *sink().lock().unwrap_or_else(|e| e.into_inner()) = new;
}

/// Shows `message` as a warning row, when a screen is up.
pub fn warn(message: String) {
    send(DialogRequest::Warn(message));
}

fn send(request: DialogRequest) -> bool {
    match sink().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(send) => send(request),
        None => false,
    }
}

/// The permission gate's UI in interactive mode. With no mode attached a
/// question reads as cancelled.
pub struct TuiPermissionUi;

impl PermissionUi for TuiPermissionUi {
    fn select(&self, title: &str, options: &[&str]) -> Option<String> {
        let (reply, answer) = mpsc::channel();
        let sent = send(DialogRequest::Select {
            title: title.to_string(),
            options: options.iter().map(|o| o.to_string()).collect(),
            reply,
        });
        if !sent {
            return None;
        }
        answer.recv().ok().flatten()
    }

    fn notify(&self, message: &str) {
        send(DialogRequest::Notify(message.to_string()));
    }

    /// The clearance card in interactive mode. With no mode attached the
    /// call reads as denied (never a silent allow).
    fn select_clearance(&self, info: &ClearanceInfo) -> ClearanceChoice {
        ask_clearance(OWN_CALL, info.clone(), None, &|| false)
    }
}

/// Shows the clearance card and waits for the answer. With `cancelled`, a
/// flag that goes up takes the card down and reads as a denial, and an "always"
/// on another card that covers this call (`covered`) takes it down and lets it run.
fn ask_clearance(
    id: u64,
    info: ClearanceInfo,
    cancelled: Option<&AtomicBool>,
    covered: &dyn Fn() -> bool,
) -> ClearanceChoice {
    let deny = |reason: Option<&str>| ClearanceChoice::Deny {
        reason: reason.map(str::to_string),
    };
    let (reply, answer) = mpsc::channel();
    if !send(DialogRequest::Clearance {
        id,
        info: Box::new(info),
        reply,
    }) {
        return deny(None);
    }
    let Some(cancelled) = cancelled else {
        return answer.recv().unwrap_or_else(|_| deny(None));
    };
    let mut looked = always_chosen();
    loop {
        match answer.recv_timeout(Duration::from_millis(50)) {
            Ok(choice) => return choice,
            Err(mpsc::RecvTimeoutError::Disconnected) => return deny(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancelled.load(Ordering::SeqCst) {
                    send(DialogRequest::HideClearance(id));
                    return deny(Some("the subagent ended"));
                }
                let now = always_chosen();
                if now != looked {
                    looked = now;
                    if covered() {
                        send(DialogRequest::HideClearance(id));
                        return ClearanceChoice::Once;
                    }
                }
            }
        }
    }
}

/// The clearance card for a call a subagent asked about: the TUI's card, named
/// for the subagent, that goes away if the subagent does.
struct RelayedUi {
    id: u64,
    request: RelayRequest,
    gate: HooPermissionGate,
}

impl PermissionUi for RelayedUi {
    fn select(&self, title: &str, options: &[&str]) -> Option<String> {
        TuiPermissionUi.select(title, options)
    }

    fn notify(&self, message: &str) {
        TuiPermissionUi.notify(message);
    }

    fn select_clearance(&self, info: &ClearanceInfo) -> ClearanceChoice {
        let mut info = info.clone();
        let call = &self.request;
        info.from = Some(call.via.clone().unwrap_or_else(|| "subagent".into()));
        info.run = call.run.clone();
        ask_clearance(self.id, info, Some(&call.cancelled), &|| {
            self.gate
                .runs_unasked(&call.tool, &call.origin, &call.input)
        })
    }
}

/// Decides the gated calls subagents ask about, with this session's own gate:
/// its config rules and session grants apply, and a call that needs a person
/// gets a card that names the subagent. Install it with
/// `hoocode_code_subagents::instance::set_clearance_relay`.
pub struct TuiClearanceRelay {
    cwd: PathBuf,
    /// One gate per session, so an "always" given to one subagent's call holds
    /// for the next one, and not for the next session's.
    gates: Mutex<HashMap<Option<PathBuf>, HooPermissionGate>>,
}

impl TuiClearanceRelay {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            gates: Mutex::new(HashMap::new()),
        }
    }
}

impl ClearanceRelay for TuiClearanceRelay {
    fn ask(&self, request: &RelayRequest) -> Option<String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let gate = self
            .gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(request.session.clone())
            .or_insert_with(|| HooPermissionGate::new(self.cwd.clone(), ApprovalChannel::Ui, None))
            .clone();
        let ui = RelayedUi {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            request: request.clone(),
            gate: gate.clone(),
        };
        gate.with_ui(Arc::new(ui))
            .check_call(&request.tool, &request.origin, &request.input)
    }
}

/// The `ask_options` tool's UI in interactive mode (`showAskOptions`). It
/// blocks the tool until the pane answers, and an abort takes the pane down.
pub struct TuiAskOptionsHost;

impl TuiAskOptionsHost {
    /// The MCP elicitation form: the same pane, without the AskUserQuestion chime.
    pub fn ask_form(&self, questions: &[AskQuestion]) -> Option<Vec<Option<String>>> {
        ask_pane(questions, None, false, &send)
    }
}

impl AskOptionsHost for TuiAskOptionsHost {
    fn has_ui(&self) -> bool {
        true
    }

    /// During `/loop auto` the tool answers from recommended options (or halts)
    /// without a pane.
    fn auto_loop_active(&self) -> bool {
        crate::auto_loop::is_active()
    }

    fn halt_loop(&self, reason: &str) {
        crate::auto_loop::halt(reason);
    }

    fn ask_options(
        &self,
        questions: &[AskQuestion],
        signal: Option<AbortSignal>,
    ) -> Option<Vec<Option<String>>> {
        ask_pane(questions, signal, true, &send)
    }
}

/// Shows the options pane through `send` and waits for the answer.
fn ask_pane(
    questions: &[AskQuestion],
    signal: Option<AbortSignal>,
    chime: bool,
    send: &dyn Fn(DialogRequest) -> bool,
) -> Option<Vec<Option<String>>> {
    let aborted = || signal.as_ref().is_some_and(AbortSignal::aborted);
    if questions.is_empty() || aborted() {
        return None;
    }
    let (reply, answer) = mpsc::channel();
    let sent = send(DialogRequest::AskOptions {
        questions: questions.to_vec(),
        reply,
        chime,
    });
    if !sent {
        return None;
    }
    loop {
        match answer.recv_timeout(Duration::from_millis(50)) {
            Ok(answers) => return answers.map(|a| a.into_iter().map(Some).collect()),
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if aborted() {
                    send(DialogRequest::HideAskOptions);
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn question() -> AskQuestion {
        AskQuestion {
            question: "Which?".into(),
            short: None,
            detail: None,
            options: Vec::new(),
            allow_custom: true,
        }
    }

    /// Two subagents ask at once: an "always" on the first card covers the second call too, so
    /// its card goes and the call runs. One it does not cover goes on waiting.
    #[test]
    fn an_always_on_one_card_answers_the_calls_it_covers() {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOOCODE_CODING_AGENT_DIR", home.path());
        let (shown, cards) = mpsc::channel();
        set_dialog_sink(Some(Box::new(move |request| shown.send(request).is_ok())));
        let work = tempfile::tempdir().unwrap();
        let relay = Arc::new(TuiClearanceRelay::new(work.path().to_path_buf()));
        let ask = |command: &str| {
            let relay = relay.clone();
            let request = RelayRequest {
                via: Some("explore".into()),
                ..RelayRequest::own(
                    "Shell",
                    &hoocode_agent_types::ToolOrigin::BuiltIn,
                    &serde_json::json!({ "command": command }),
                )
            };
            let cancelled = request.cancelled.clone();
            let asking = hoocode_runtime::spawn_named_thread("ask", move || relay.ask(&request));
            (asking.unwrap(), cancelled)
        };
        let card = || match cards.recv_timeout(Duration::from_secs(10)) {
            Ok(DialogRequest::Clearance { id, reply, .. }) => (id, reply),
            _ => panic!("no card"),
        };
        let (first, _) = ask("zzbuild one");
        let (_, answer) = card();
        let (second, _) = ask("zzbuild two");
        let (covered, _second_reply) = card();
        let (third, stop) = ask("zzother");
        let (_, _third_reply) = card();

        answer.send(ClearanceChoice::Always).unwrap();
        assert_eq!(first.join().unwrap(), None);
        assert_eq!(second.join().unwrap(), None, "the always covers it");
        let hidden = std::iter::from_fn(|| cards.recv_timeout(Duration::from_secs(10)).ok())
            .find_map(|request| match request {
                DialogRequest::HideClearance(id) => Some(id),
                _ => None,
            });
        assert_eq!(hidden, Some(covered));
        assert!(!third.is_finished(), "nobody answered this one");
        stop.store(true, Ordering::SeqCst);
        assert!(third.join().unwrap().is_some());
        set_dialog_sink(None);
    }

    #[test]
    fn only_the_ask_options_tool_chimes() {
        // The tool path passes `chime: true`; the elicitation path must not.
        let questions = [question()];
        let tool = Cell::new(None);
        let _ = ask_pane(&questions, None, true, &|r| {
            if let DialogRequest::AskOptions { chime, .. } = r {
                tool.set(Some(chime));
            }
            false
        });
        assert_eq!(tool.get(), Some(true));

        let form = Cell::new(None);
        let _ = ask_pane(&questions, None, false, &|r| {
            if let DialogRequest::AskOptions { chime, .. } = r {
                form.set(Some(chime));
            }
            false
        });
        assert_eq!(form.get(), Some(false));
    }
}
