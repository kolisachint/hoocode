//! Port of hoocode `test/context-gc.test.ts`, the "context GC x dedup
//! pointers" cases of `test/read-dedup.test.ts`,
//! `test/read-edit-gc-sequence-matrix.test.ts`, and the GC case of
//! `test/edit-encoding-recovery-loop.test.ts` (v0.5.89).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hoocode_agent_types::AgentMessage;
use hoocode_code_tool_api::{SessionBranch, ToolContext};
use hoocode_code_tools_fs::*;
use serde_json::{json, Value};

fn msg(value: Value) -> AgentMessage {
    serde_json::from_value(value).expect("agent message")
}

fn assistant_call(id: &str, name: &str, path: &str) -> AgentMessage {
    msg(
        json!({"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": name, "arguments": {"path": path}}]}),
    )
}

fn read_range_call(id: &str, path: &str, offset: Option<u64>, limit: Option<u64>) -> AgentMessage {
    let mut args = json!({"path": path});
    if let Some(o) = offset {
        args["offset"] = o.into();
    }
    if let Some(l) = limit {
        args["limit"] = l.into();
    }
    msg(
        json!({"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": "Read", "arguments": args}]}),
    )
}

fn bash_call(id: &str, command: &str) -> AgentMessage {
    msg(
        json!({"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": "Shell", "arguments": {"command": command}}]}),
    )
}

fn result(id: &str, tool: &str, text: &str, is_error: bool) -> AgentMessage {
    msg(
        json!({"role": "toolResult", "toolCallId": id, "toolName": tool, "content": [{"type": "text", "text": text}], "isError": is_error}),
    )
}

fn text_of(m: &AgentMessage) -> String {
    match m {
        AgentMessage::ToolResult(r) => r
            .content
            .iter()
            .filter_map(|c| match c {
                hoocode_ai_types::Content::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect(),
        _ => String::new(),
    }
}

fn gc(messages: &[AgentMessage], pressure: f64) -> Vec<AgentMessage> {
    evict_superseded_reads(
        messages,
        &ContextGcOptions {
            cwd: PathBuf::from("/project"),
            budget_pressure: pressure,
        },
    )
    .unwrap_or_else(|| messages.to_vec())
}

fn changed(messages: &[AgentMessage]) -> bool {
    evict_superseded_reads(
        messages,
        &ContextGcOptions {
            cwd: PathBuf::from("/project"),
            budget_pressure: 0.0,
        },
    )
    .is_some()
}

// --- evictSupersededReads ---

#[test]
fn stubs_reads_superseded_by_edits_or_rereads() {
    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "old contents", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "ok", false),
    ];
    let out = gc(&msgs, 0.0);
    assert!(text_of(&out[1]).contains("[Superseded read of src/a.ts elided"));
    assert!(text_of(&out[1]).contains("modified after this read"));
    assert_eq!(text_of(&out[3]), "ok");

    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "first", false),
        assistant_call("r2", "Read", "src/a.ts"),
        result("r2", "Read", "second", false),
    ];
    let out = gc(&msgs, 0.0);
    assert!(text_of(&out[1]).contains("read again later"));
    assert_eq!(text_of(&out[3]), "second");

    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "contents", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "Could not find text", true),
    ];
    assert!(!changed(&msgs));

    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "a", false),
        assistant_call("e1", "Edit", "src/b.ts"),
        result("e1", "Edit", "ok", false),
    ];
    assert!(!changed(&msgs));

    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "a", false),
        assistant_call("e1", "Edit", "/project/src/a.ts"),
        result("e1", "Edit", "ok", false),
    ];
    assert!(text_of(&gc(&msgs, 0.0)[1]).starts_with("[Superseded read"));

    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "a", false),
    ];
    assert!(!changed(&msgs));
}

#[test]
fn read_ranges_decide_supersession() {
    let disjoint = vec![
        read_range_call("r1", "big.ts", Some(1), Some(40)),
        result("r1", "Read", "lines 1-40", false),
        read_range_call("r2", "big.ts", Some(200), Some(60)),
        result("r2", "Read", "lines 200-260", false),
    ];
    assert!(!changed(&disjoint));

    let alternating = vec![
        read_range_call("r1", "big.ts", Some(1), Some(40)),
        result("r1", "Read", "A1", false),
        read_range_call("r2", "big.ts", Some(200), Some(60)),
        result("r2", "Read", "B1", false),
        read_range_call("r3", "big.ts", Some(1), Some(40)),
        result("r3", "Read", "A2", false),
        read_range_call("r4", "big.ts", Some(200), Some(60)),
        result("r4", "Read", "B2", false),
    ];
    let out = gc(&alternating, 0.0);
    assert!(text_of(&out[1]).starts_with("[Superseded read"));
    assert!(text_of(&out[3]).starts_with("[Superseded read"));
    assert_eq!(text_of(&out[5]), "A2");
    assert_eq!(text_of(&out[7]), "B2");

    let overlap = vec![
        read_range_call("r1", "big.ts", Some(1), Some(40)),
        result("r1", "Read", "1-40", false),
        read_range_call("r2", "big.ts", Some(30), Some(20)),
        result("r2", "Read", "30-49", false),
    ];
    assert!(text_of(&gc(&overlap, 0.0)[1]).starts_with("[Superseded read"));

    let whole = vec![
        read_range_call("r1", "big.ts", Some(500), Some(10)),
        result("r1", "Read", "500-509", false),
        read_range_call("r2", "big.ts", None, None),
        result("r2", "Read", "whole", false),
    ];
    assert!(text_of(&gc(&whole, 0.0)[1]).starts_with("[Superseded read"));

    let mutated = vec![
        read_range_call("r1", "big.ts", Some(1), Some(40)),
        result("r1", "Read", "1-40", false),
        read_range_call("r2", "big.ts", Some(200), Some(60)),
        result("r2", "Read", "200-259", false),
        assistant_call("w1", "Write", "big.ts"),
        result("w1", "Write", "ok", false),
    ];
    let out = gc(&mutated, 0.0);
    assert!(
        text_of(&out[1]).starts_with("[Superseded read")
            && text_of(&out[3]).starts_with("[Superseded read")
    );
}

#[test]
fn bash_output_eviction_under_pressure() {
    let big = "x".repeat(3000);
    let run = |cmd: &str, text: &str, pressure: f64, is_error: bool| {
        text_of(
            &gc(
                &[bash_call("b1", cmd), result("b1", "Shell", text, is_error)],
                pressure,
            )[1],
        )
    };
    assert_eq!(run("cat big.log", &big, 0.0, false), big);
    assert_eq!(run("ls", "small", 0.7, false), "small");
    assert_eq!(
        run("cat big.log", &big, 0.7, false),
        "[Bash output elided at 70% token budget — re-run if needed.]"
    );
    assert_eq!(run("psql -c 'select 1'", &big, 0.7, false), big);
    assert_eq!(run("rm -rf build", "removed", 0.9, false), "removed");
    assert_eq!(run("echo hi > out.txt", "", 0.9, false), "");
    assert_eq!(
        run("ls", "small", 0.85, false),
        "[Bash output elided at 85% token budget — re-run if needed.]"
    );
    assert_eq!(run("cat big.log", &big, 0.9, true), big);
}

#[test]
fn pressure_latch_tracks_rises_and_resets_after_a_collapse() {
    let mut latch = BudgetPressureLatch::new();
    assert_eq!(latch.update(50, 100), 0.5);
    assert_eq!(latch.update(40, 100), 0.5);
    assert_eq!(latch.update(30, 100), 0.3);
    assert_eq!(latch.update(500, 100), 1.0);
    assert_eq!(latch.update(5, 0), 0.0);
}

// --- ContextGc: stubs are committed in batches at pressure bands ---

fn budget(pressure: f64) -> ContextGcOptions {
    ContextGcOptions {
        cwd: PathBuf::from("/project"),
        budget_pressure: pressure,
    }
}

/// `ContextGc::apply` with the unchanged array when nothing is stubbed.
fn stateful(state: &mut ContextGc, messages: &[AgentMessage], pressure: f64) -> Vec<AgentMessage> {
    state
        .apply(messages, &budget(pressure))
        .unwrap_or_else(|| messages.to_vec())
}

/// A bash call and a 3000-char output (over the 2000-unit threshold).
fn big_bash(id: &str, command: &str) -> [AgentMessage; 2] {
    [
        bash_call(id, command),
        result(id, "Shell", &"x".repeat(3000), false),
    ]
}

#[test]
fn tier_zero_never_stubs_superseded_reads() {
    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "old contents", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "ok", false),
    ];
    let mut state = ContextGc::new();
    assert!(state.apply(&msgs, &budget(0.0)).is_none());
    assert!(state.apply(&msgs, &budget(0.0)).is_none());
    assert!(state.apply(&msgs, &budget(0.59)).is_none());
    assert_eq!(text_of(&msgs[1]), "old contents");
}

#[test]
fn crossing_sixty_percent_stubs_then_later_candidates_wait() {
    let mut msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "old contents", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "ok", false),
    ];
    msgs.extend(big_bash("b1", "cat big.log"));
    let mut state = ContextGc::new();
    let first = stateful(&mut state, &msgs, 0.6);
    assert!(text_of(&first[1]).starts_with("[Superseded read of src/a.ts elided"));
    // The bash output is the last result: the model has not seen it yet, so it
    // is not committed.
    assert_eq!(text_of(&first[5]), "x".repeat(3000));

    // New candidates after the band was crossed: a superseded read and a
    // long bash output. Neither may be stubbed while the band stays at 1.
    msgs.push(assistant_call("r2", "Read", "src/d.ts"));
    msgs.push(result("r2", "Read", "d1", false));
    msgs.push(assistant_call("r3", "Read", "src/d.ts"));
    msgs.push(result("r3", "Read", "d2", false));
    msgs.extend(big_bash("b2", "cat other.log"));
    for pressure in [0.65, 0.7] {
        let out = stateful(&mut state, &msgs, pressure);
        assert_eq!(text_of(&out[1]), text_of(&first[1]));
        assert_eq!(text_of(&out[5]), text_of(&first[5]));
        assert_eq!(text_of(&out[7]), "d1");
        assert_eq!(text_of(&out[9]), "d2");
        assert_eq!(text_of(&out[11]), "x".repeat(3000));
    }
}

#[test]
fn crossing_eighty_percent_commits_new_candidates_in_one_batch() {
    let mut msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "old", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "ok", false),
    ];
    let mut state = ContextGc::new();
    assert!(state.apply(&msgs, &budget(0.5)).is_none());
    let crossed = stateful(&mut state, &msgs, 0.65);
    assert!(text_of(&crossed[1]).starts_with("[Superseded read of src/a.ts elided"));

    // Band 1 again: a new superseded read and a short bash output stay as
    // they are.
    msgs.push(assistant_call("r2", "Read", "src/b.ts"));
    msgs.push(result("r2", "Read", "b1", false));
    msgs.push(assistant_call("r3", "Read", "src/b.ts"));
    msgs.push(result("r3", "Read", "b2", false));
    msgs.push(bash_call("b2", "ls"));
    msgs.push(result("b2", "Shell", "small", false));
    let out = stateful(&mut state, &msgs, 0.7);
    assert!(text_of(&out[1]).starts_with("[Superseded read of src/a.ts elided"));
    assert_eq!(text_of(&out[5]), "b1");
    assert_eq!(text_of(&out[9]), "small");

    // Band 2: the new superseded read and the short bash output are committed
    // in this call; a side-effect command is not stubbed.
    msgs.push(bash_call("b3", "rm -rf build"));
    msgs.push(result("b3", "Shell", "removed", false));
    msgs.extend(big_bash("b4", "cat big.log"));
    let out = stateful(&mut state, &msgs, 0.8);
    assert!(text_of(&out[5]).starts_with("[Superseded read of src/b.ts elided"));
    assert_eq!(
        text_of(&out[9]),
        "[Bash output elided at 80% token budget — re-run if needed.]"
    );
    assert_eq!(text_of(&out[11]), "removed");
    // The last result is after the last assistant message: not committed.
    assert_eq!(text_of(&out[13]), "x".repeat(3000));

    // Same band again: a new short bash output is not stubbed.
    msgs.push(bash_call("b5", "ls"));
    msgs.push(result("b5", "Shell", "small2", false));
    let out = stateful(&mut state, &msgs, 0.85);
    assert_eq!(text_of(&out[15]), "small2");
}

#[test]
fn pressure_drop_after_a_reset_recommits() {
    let mut state = ContextGc::new();
    let mut first_msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "old", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "ok", false),
    ];
    first_msgs.extend(big_bash("b1", "cat big.log"));
    let first = stateful(&mut state, &first_msgs, 0.9);
    assert!(text_of(&first[1]).starts_with("[Superseded read"));
    assert_eq!(text_of(&first[5]), "x".repeat(3000));

    // Compaction resets the latch and pressure falls to tier 0: the batch is
    // recommitted (the superseded read is stubbed), and nothing else changes.
    let mut second_msgs = vec![
        assistant_call("r2", "Read", "src/c.ts"),
        result("r2", "Read", "c1", false),
        assistant_call("e2", "Edit", "src/c.ts"),
        result("e2", "Edit", "ok", false),
    ];
    second_msgs.extend(big_bash("b2", "cat other.log"));
    let out = stateful(&mut state, &second_msgs, 0.3);
    assert!(text_of(&out[1]).starts_with("[Superseded read of src/c.ts elided"));
    assert_eq!(text_of(&out[5]), "x".repeat(3000));

    // Pressure climbs back into band 1: bash outputs are committed with the
    // stub text at 70%.
    second_msgs.extend(big_bash("b3", "cat third.log"));
    let out = stateful(&mut state, &second_msgs, 0.7);
    assert_eq!(
        text_of(&out[5]),
        "[Bash output elided at 70% token budget — re-run if needed.]"
    );
    // Last result, not yet seen by the model: not committed.
    assert_eq!(text_of(&out[7]), "x".repeat(3000));
}

#[test]
fn results_after_the_last_assistant_message_wait_for_the_next_commit() {
    let mut msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "old", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "ok", false),
    ];
    msgs.extend(big_bash("b1", "cat big.log"));
    let mut state = ContextGc::new();
    let first = stateful(&mut state, &msgs, 0.6);
    assert!(text_of(&first[1]).starts_with("[Superseded read of src/a.ts elided"));
    assert_eq!(text_of(&first[5]), "x".repeat(3000));

    // The model answers with a new call. The bash output is now before the
    // last assistant message, so the next band change commits it.
    msgs.push(bash_call("n1", "ls"));
    msgs.push(result("n1", "Shell", "small", false));
    let out = stateful(&mut state, &msgs, 0.8);
    assert_eq!(
        text_of(&out[5]),
        "[Bash output elided at 80% token budget — re-run if needed.]"
    );
    assert_eq!(text_of(&out[7]), "small");
}

#[test]
fn reused_call_id_does_not_take_an_old_stub() {
    let mut msgs = vec![
        assistant_call("call_0", "Read", "src/a.ts"),
        result("call_0", "Read", "old contents", false),
        assistant_call("e1", "Edit", "src/a.ts"),
        result("e1", "Edit", "ok", false),
        bash_call("n1", "ls"),
        result("n1", "Shell", "small", false),
    ];
    let mut state = ContextGc::new();
    let first = stateful(&mut state, &msgs, 0.6);
    assert!(text_of(&first[1]).starts_with("[Superseded read of src/a.ts elided"));

    // Later turns reuse `call_0` for a different read and a different tool.
    // Same band, so nothing is committed: only the original result is stubbed.
    msgs.push(assistant_call("call_0", "Read", "src/c.ts"));
    msgs.push(result("call_0", "Read", "c contents", false));
    msgs.push(bash_call("call_0", "ls"));
    msgs.push(result("call_0", "Shell", "c contents", false));
    msgs.push(bash_call("n2", "pwd"));
    msgs.push(result("n2", "Shell", "/project", false));
    let out = stateful(&mut state, &msgs, 0.7);
    assert!(text_of(&out[1]).starts_with("[Superseded read of src/a.ts elided"));
    assert_eq!(text_of(&out[7]), "c contents");
    assert_eq!(text_of(&out[9]), "c contents");
}

// --- read-dedup.test.ts: context GC x dedup pointers ---

#[test]
fn dedup_pointers_neither_supersede_nor_get_stubbed() {
    let pointer = "[Already in context: src/a.ts (lines 1-3) is unchanged since the read in call r1 — reuse that output instead of re-reading.]";
    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "contents", false),
        assistant_call("r2", "Read", "src/a.ts"),
        result("r2", "Read", pointer, false),
    ];
    assert!(!changed(&msgs));
    let msgs = vec![
        assistant_call("r1", "Read", "src/a.ts"),
        result("r1", "Read", "contents", false),
        assistant_call("r2", "Read", "src/a.ts"),
        result("r2", "Read", "newer", false),
    ];
    assert!(text_of(&gc(&msgs, 0.0)[1]).starts_with("[Superseded read"));
}

// --- read-edit-gc-sequence-matrix.test.ts ---

const INITIAL: &str = "line1 alpha\nline2 beta\nline3 gamma\nline4\u{a0}delta\n";

struct Branch(Arc<Mutex<Vec<AgentMessage>>>);

impl SessionBranch for Branch {
    fn get_branch(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|m| serde_json::to_value(m).unwrap())
            .collect()
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What `read` should deliver for `(offset, limit)` against `disk`.
fn delivered(disk: &str, offset: Option<usize>, limit: Option<usize>) -> String {
    let lines: Vec<&str> = disk.split('\n').collect();
    let start = offset.unwrap_or(1) - 1;
    let end = limit.map_or(lines.len(), |l| (start + l).min(lines.len()));
    lines[start.min(lines.len())..end].join("\n")
}

fn strip_notice(text: &str) -> String {
    let re = regex::Regex::new(r"\n\n\[(Showing lines|\d+ more lines) [^\]]*\]\s*$").unwrap();
    re.replace(text, "").into_owned()
}

struct Transcript {
    cwd: PathBuf,
    msgs: Arc<Mutex<Vec<AgentMessage>>>,
    seq: usize,
}

/// A process-unique call id. read-dedup keeps its content stamps per call id
/// in a process-wide map (as hoocode does per module), and these tests run
/// in parallel, so ids must not repeat across transcripts.
fn next_call_id() -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    format!(
        "call-{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

impl Transcript {
    fn push(&self, m: AgentMessage) -> usize {
        let mut msgs = self.msgs.lock().unwrap();
        msgs.push(m);
        msgs.len() - 1
    }

    fn read(&mut self, offset: Option<usize>, limit: Option<usize>) -> (usize, String) {
        self.seq += 1;
        let id = next_call_id();
        let mut args = json!({"path": "f.txt"});
        if let Some(o) = offset {
            args["offset"] = o.into();
        }
        if let Some(l) = limit {
            args["limit"] = l.into();
        }
        self.push(msg(json!({"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": "Read", "arguments": args}]})));
        let tool = create_read_tool_definition(
            &self.cwd,
            ReadToolOptions {
                dedup_reads: true,
                ..Default::default()
            },
        );
        let ctx = ToolContext {
            available_models: Vec::new(),
            cwd: None,
            session_file: None,
            model: None,
            session_manager: Some(Arc::new(Branch(self.msgs.clone()))),
        };
        let res = (tool.execute)(id.clone(), args, None, None, Some(&ctx)).unwrap();
        let text: String = res
            .content
            .iter()
            .filter_map(|c| match c {
                hoocode_ai_types::Content::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect();
        let index = self.push(result(&id, "Read", &text, false));
        (index, text)
    }

    fn edit(&mut self, edits: Value) -> bool {
        self.seq += 1;
        let id = next_call_id();
        let args = json!({"path": "f.txt", "edits": edits});
        self.push(msg(json!({"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": "Edit", "arguments": args}]})));
        let tool = create_edit_tool_definition(&self.cwd, EditToolOptions::default());
        match (tool.execute)(id.clone(), args, None, None, None) {
            Ok(_) => {
                self.push(result(&id, "Edit", "ok", false));
                true
            }
            Err(e) => {
                self.push(result(&id, "Edit", &e.to_string(), true));
                false
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Op {
    WholeRead,
    RangeRead,
    Edit,
    InvisibleEdit,
    Gc,
    Rewrite,
}

const OPS: [Op; 6] = [
    Op::WholeRead,
    Op::RangeRead,
    Op::Edit,
    Op::InvisibleEdit,
    Op::Gc,
    Op::Rewrite,
];

fn label(seq: &[Op]) -> String {
    seq.iter()
        .map(|op| match op {
            Op::WholeRead => 'R',
            Op::RangeRead => 'r',
            Op::Edit => 'E',
            Op::InvisibleEdit => 'X',
            Op::Gc => 'G',
            Op::Rewrite => 'U',
        })
        .collect()
}

struct ReadLog {
    index: usize,
    offset: Option<usize>,
    limit: Option<usize>,
    text: String,
}

fn run_sequence(seq: &[Op]) -> Vec<String> {
    let dir = TempDir::new("sequence-matrix-");
    let abs = dir.0.join("f.txt");
    std::fs::write(&abs, INITIAL).unwrap();
    let mut t = Transcript {
        cwd: dir.0.clone(),
        msgs: Arc::default(),
        seq: 0,
    };
    let mut view: Option<Vec<AgentMessage>> = None;
    let mut log: Vec<ReadLog> = Vec::new();
    let mut edit_counter = 0;
    let mut last_edit_failed = false;
    let mut found = Vec::new();
    let name = label(seq);
    let mut flag = |rule: &str| found.push(format!("{name}: {rule}"));
    let is_stub = |s: &str| s.starts_with("[Superseded read");

    for op in seq {
        let disk = std::fs::read_to_string(&abs).unwrap();
        match op {
            Op::WholeRead | Op::RangeRead => {
                let (offset, limit) = if matches!(op, Op::WholeRead) {
                    (None, None)
                } else {
                    (Some(2), Some(2))
                };
                let (index, text) = t.read(offset, limit);
                if text.starts_with("[Already in context:") {
                    let covering = log.iter().rev().find(|r| {
                        let rs = r.offset.unwrap_or(1) as f64;
                        let re = r.limit.map_or(f64::INFINITY, |l| rs + l as f64);
                        let qs = offset.unwrap_or(1) as f64;
                        let qe = limit.map_or(f64::INFINITY, |l| qs + l as f64);
                        rs <= qs && re >= qe
                    });
                    match covering {
                        None => flag("a pointer named no earlier read that covers the request"),
                        Some(c) => {
                            if strip_notice(&c.text) != delivered(&disk, c.offset, c.limit) {
                                flag("a pointer claimed the file was unchanged when it was not");
                            }
                            let current = view
                                .clone()
                                .unwrap_or_else(|| t.msgs.lock().unwrap().clone());
                            if is_stub(&text_of(&current[c.index])) {
                                flag("a pointer named a read that GC had already elided");
                            }
                        }
                    }
                    if last_edit_failed {
                        flag("a re-read after a failed edit was answered with a pointer");
                    }
                } else {
                    if strip_notice(&text) != delivered(&disk, offset, limit) {
                        flag("a read returned content that is not what is on disk");
                    }
                    log.push(ReadLog {
                        index,
                        offset,
                        limit,
                        text,
                    });
                }
                last_edit_failed = false;
            }
            Op::Edit | Op::InvisibleEdit => {
                let targets = ["line1 alpha", "line2 beta", "line3 gamma"];
                let target = targets[edit_counter % targets.len()];
                edit_counter += 1;
                let edits = if matches!(op, Op::Edit) {
                    json!([{"oldText": target, "newText": format!("{target} EDIT{edit_counter}")}])
                } else {
                    json!([{"oldText": "line4 delta", "newText": "line4 delta"}])
                };
                let ok = t.edit(edits);
                let after = std::fs::read_to_string(&abs).unwrap();
                if ok && after == disk {
                    flag("an edit reported success without changing the file");
                }
                if !ok && after != disk {
                    flag("an edit that failed still wrote to the file");
                }
                if matches!(op, Op::InvisibleEdit) && ok {
                    flag("an edit invisible to matching reported success");
                }
                if matches!(op, Op::Edit) && !ok {
                    flag("a well-formed edit was rejected");
                }
                last_edit_failed = !ok;
            }
            Op::Rewrite => {
                std::fs::write(&abs, format!("{disk}line5 written by someone else\n")).unwrap();
                last_edit_failed = false;
            }
            Op::Gc => {
                let msgs = t.msgs.lock().unwrap().clone();
                let rewritten = evict_superseded_reads(
                    &msgs,
                    &ContextGcOptions {
                        cwd: dir.0.clone(),
                        budget_pressure: 0.0,
                    },
                );
                let out = rewritten.clone().unwrap_or_else(|| msgs.clone());
                for r in &log {
                    if !is_stub(&text_of(&out[r.index])) {
                        continue;
                    }
                    let later_mutate = msgs.iter().enumerate().any(|(j, m)| {
                        j > r.index
                            && matches!(m, AgentMessage::ToolResult(res) if (res.tool_name == "Edit" || res.tool_name == "Write") && !res.is_error)
                    });
                    let later_read = log.iter().any(|o| o.index > r.index);
                    if !later_mutate && !later_read {
                        flag("GC elided a read that nothing had superseded");
                    }
                }
                // Unchanged: hoocode gets the same (live) array back.
                view = rewritten;
            }
        }
    }
    found
}

fn all_sequences(max: usize) -> Vec<Vec<Op>> {
    let mut out = Vec::new();
    fn walk(prefix: Vec<Op>, max: usize, out: &mut Vec<Vec<Op>>) {
        if !prefix.is_empty() {
            out.push(prefix.clone());
        }
        if prefix.len() == max {
            return;
        }
        for op in OPS {
            let mut next = prefix.clone();
            next.push(op);
            walk(next, max, out);
        }
    }
    walk(Vec::new(), max, &mut out);
    out
}

#[test]
fn sequence_matrix_holds_every_invariant() {
    let sequences = all_sequences(3);
    assert_eq!(sequences.len(), 258);
    let violations: Vec<String> = sequences.iter().flat_map(|s| run_sequence(s)).collect();
    assert_eq!(violations, Vec::<String>::new());
}

#[test]
fn pointer_fires_while_unchanged_and_stops_when_changed() {
    let dir = TempDir::new("sequence-matrix-stamp-");
    let abs = dir.0.join("f.txt");
    std::fs::write(&abs, "line1\nline2\nline3\nline4\n").unwrap();
    let mut t = Transcript {
        cwd: dir.0.clone(),
        msgs: Arc::default(),
        seq: 0,
    };
    let kind = |text: String| {
        if text.starts_with("[Already in context:") {
            "pointer"
        } else {
            "content"
        }
    };
    assert_eq!(kind(t.read(None, None).1), "content");
    assert_eq!(kind(t.read(None, None).1), "pointer");
    assert_eq!(kind(t.read(Some(2), Some(2)).1), "pointer");
    std::fs::write(&abs, "line1\nline2 changed\nline3\nline4\n").unwrap();
    assert_eq!(kind(t.read(None, None).1), "content");
    assert_eq!(kind(t.read(None, None).1), "pointer");
    std::fs::write(&abs, "line1\nline2 CHANGED\nline3\nline4\n").unwrap();
    assert_eq!(kind(t.read(None, None).1), "content");
}

// --- edit-encoding-recovery-loop.test.ts: GC keeps evicting ---

#[test]
fn gc_evicts_the_superseded_read_once_the_loop_moves_on() {
    let dir = TempDir::new("edit-recovery-loop-");
    std::fs::write(dir.0.join("gc.ts"), "const v = 1;\n").unwrap();
    let mut t = Transcript {
        cwd: dir.0.clone(),
        msgs: Arc::default(),
        seq: 0,
    };
    // Transcript::read/edit target f.txt; drive gc.ts directly.
    let path = Path::new("gc.ts");
    let read = |t: &mut Transcript| {
        t.seq += 1;
        let id = next_call_id();
        let args = json!({"path": path.to_string_lossy()});
        t.push(msg(json!({"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": "Read", "arguments": args}]})));
        let tool = create_read_tool_definition(
            &t.cwd,
            ReadToolOptions {
                dedup_reads: true,
                ..Default::default()
            },
        );
        let ctx = ToolContext {
            available_models: Vec::new(),
            cwd: None,
            session_file: None,
            model: None,
            session_manager: Some(Arc::new(Branch(t.msgs.clone()))),
        };
        let res = (tool.execute)(id.clone(), args, None, None, Some(&ctx)).unwrap();
        let text = match &res.content[0] {
            hoocode_ai_types::Content::Text(x) => x.text.clone(),
            _ => unreachable!(),
        };
        t.push(result(&id, "Read", &text, false));
    };
    read(&mut t);
    t.seq += 1;
    let id = next_call_id();
    let args =
        json!({"path": "gc.ts", "edits": [{"oldText": "const v = 1;", "newText": "const v = 2;"}]});
    t.push(msg(json!({"role": "assistant", "content": [{"type": "toolCall", "id": id, "name": "Edit", "arguments": args}]})));
    (create_edit_tool_definition(&t.cwd, EditToolOptions::default()).execute)(
        id.clone(),
        args,
        None,
        None,
        None,
    )
    .unwrap();
    t.push(result(&id, "Edit", "ok", false));
    read(&mut t);
    let msgs = t.msgs.lock().unwrap().clone();
    let out = evict_superseded_reads(
        &msgs,
        &ContextGcOptions {
            cwd: dir.0.clone(),
            budget_pressure: 0.0,
        },
    )
    .unwrap();
    let reads: Vec<String> = out
        .iter()
        .filter(|m| matches!(m, AgentMessage::ToolResult(r) if r.tool_name == "Read"))
        .map(text_of)
        .collect();
    assert!(reads[0].contains("Superseded read"));
    assert!(reads[1].contains("const v = 2;"));
}

// --- Reused call ids (OpenAI-compatible `call_0`) ---

#[test]
fn a_reused_id_pairs_each_result_with_its_own_call() {
    // Both calls are `call_0`. The first result is a.ts's read; b.ts is then
    // read and edited. With a map by id alone, the first result took b.ts's
    // path and was stubbed as superseded by b.ts's edit.
    let msgs = vec![
        assistant_call("call_0", "Read", "src/a.ts"),
        result("call_0", "Read", "a contents", false),
        assistant_call("call_0", "Read", "src/b.ts"),
        result("call_0", "Read", "b contents", false),
        assistant_call("call_1", "Edit", "src/b.ts"),
        result("call_1", "Edit", "ok", false),
    ];
    let out = gc(&msgs, 0.0);
    assert_eq!(text_of(&out[1]), "a contents");
    assert!(text_of(&out[3]).starts_with("[Superseded read of src/b.ts elided"));

    // The committing GC agrees.
    let mut state = ContextGc::new();
    let out = stateful(&mut state, &msgs, 0.6);
    assert_eq!(text_of(&out[1]), "a contents");
    assert!(text_of(&out[3]).starts_with("[Superseded read of src/b.ts elided"));
}

#[test]
fn a_reused_id_takes_its_own_shell_command() {
    // The first `call_0` is a side-effect command, the second a plain cat.
    let msgs = vec![
        bash_call("call_0", "rm -rf build"),
        result("call_0", "Shell", "removed", false),
        bash_call("call_0", "cat log"),
        result("call_0", "Shell", "log", false),
        bash_call("call_1", "ls"),
        result("call_1", "Shell", "files", false),
    ];
    let mut state = ContextGc::new();
    let out = stateful(&mut state, &msgs, 0.8);
    assert_eq!(text_of(&out[1]), "removed");
    assert_eq!(
        text_of(&out[3]),
        "[Bash output elided at 80% token budget — re-run if needed.]"
    );
}

#[test]
fn a_repeat_of_a_stubbed_result_under_a_reused_id_keeps_its_text() {
    // Same id, same file, same text twice: the first is superseded by the
    // second; the second must stay readable.
    let msgs = vec![
        assistant_call("call_0", "Read", "src/a.ts"),
        result("call_0", "Read", "same", false),
        assistant_call("call_0", "Read", "src/a.ts"),
        result("call_0", "Read", "same", false),
        assistant_call("call_1", "Shell", "x"),
    ];
    let out = gc(&msgs, 0.0);
    assert!(text_of(&out[1]).starts_with("[Superseded read"));
    assert_eq!(text_of(&out[3]), "same");
    let mut state = ContextGc::new();
    let out = stateful(&mut state, &msgs, 0.6);
    assert!(text_of(&out[1]).starts_with("[Superseded read"));
    assert_eq!(text_of(&out[3]), "same");
}
