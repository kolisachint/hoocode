//! The Image tool's gate (`evaluate` and `HooPermissionGate`): it asks like a `dangerous` tool,
//! plan and Write/Edit-denying modes block it ahead of every allow, its detail is the call's
//! fields as card rows, and "Always" lasts for one gate's session and is never written to config.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use hoocode_agent_types::ToolOrigin;
use hoocode_code_permissions::{
    describe_tool, evaluate, is_approval_tool, reach_for, ApprovalChannel, ClearanceChoice,
    ClearanceInfo, ClearanceRelay, HeadlessClearanceRelay, HooPermissionGate, PermissionUi,
    ReachCell, RelayRequest, Verdict, GATED_TOOLS,
};
use serde_json::{json, Value};

use crate::support::EmptyAgentDir;

const UI: ApprovalChannel = ApprovalChannel::Ui;
const PRINT: ApprovalChannel = ApprovalChannel::Headless { fail_closed: false };
const RPC: ApprovalChannel = ApprovalChannel::Headless { fail_closed: true };
const DETACHED: ApprovalChannel = ApprovalChannel::Detached;
const SESSION_NOTICE: &str = "Image always allowed in this session";

fn image_input() -> Value {
    json!({"action": "create", "prompt": "a red fox", "model": "openai/gpt-image-1"})
}

/// A merged config whose active mode is `mode`, with `rules` as that mode's entries.
fn config(mode: &str, rules: Value, extra: Value) -> Value {
    let mut config = json!({"active_mode": mode, "modes": {mode: rules}});
    for (key, value) in extra.as_object().cloned().unwrap_or_default() {
        config[key] = value;
    }
    config
}

fn verdict(config: &Value, origin: &ToolOrigin, channel: ApprovalChannel) -> Verdict {
    let cwd = tempfile::tempdir().unwrap();
    evaluate(
        config.as_object().unwrap(),
        cwd.path(),
        "Image",
        origin,
        &image_input(),
        channel,
    )
}

fn built_in() -> ToolOrigin {
    ToolOrigin::BuiltIn
}

fn cell(on: bool, qualifier: Option<&str>) -> ReachCell {
    ReachCell {
        on,
        qualifier: qualifier.map(str::to_string),
    }
}

fn denied_in(mode: &str) -> Verdict {
    Verdict::Block(format!(
        "Tool \"Image\" is denied in mode \"{mode}\" (it makes files and costs quota). Switch to \"/mode build\" to use it."
    ))
}

fn needs_approval(mode: &str) -> Verdict {
    Verdict::Block(format!(
        "Tool \"Image\" needs approval, but no client can answer in this session, so nothing was done: say so in your answer. Add it to auto_allow for mode \"{mode}\" in hoo-config.json to allow it."
    ))
}

/// A UI answering scripted clearance choices, counting prompts and notices.
struct ScriptedUi {
    answers: Mutex<VecDeque<ClearanceChoice>>,
    prompted: Mutex<usize>,
    notices: Mutex<Vec<String>>,
}

impl ScriptedUi {
    fn new(answers: Vec<ClearanceChoice>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            prompted: Mutex::new(0),
            notices: Mutex::new(Vec::new()),
        })
    }

    fn prompts(&self) -> usize {
        *self.prompted.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn notices(&self) -> Vec<String> {
        self.notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl PermissionUi for ScriptedUi {
    fn select(&self, _title: &str, _options: &[&str]) -> Option<String> {
        None
    }

    fn notify(&self, message: &str) {
        self.notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(message.to_string());
    }

    fn select_clearance(&self, _info: &ClearanceInfo) -> ClearanceChoice {
        *self.prompted.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or(ClearanceChoice::Deny { reason: None })
    }
}

fn gate(cwd: &Path, ui: Arc<ScriptedUi>) -> HooPermissionGate {
    HooPermissionGate::new(
        cwd.to_path_buf(),
        ApprovalChannel::Ui,
        Some(ui as Arc<dyn PermissionUi>),
    )
}

fn ask(gate: &HooPermissionGate) -> Option<String> {
    gate.check_call("Image", &built_in(), &image_input())
}

#[test]
fn image_is_a_gated_built_in_and_not_a_plugin_name() {
    assert!(GATED_TOOLS.contains(&"Image"));
    assert!(is_approval_tool("Image", &built_in()));
    let plugin = ToolOrigin::Plugin {
        plugin: "p".into(),
        tool: "Image".into(),
    };
    assert!(!is_approval_tool("Image", &plugin));
}

#[test]
fn image_asks_in_the_ui_and_skip_permissions_does_not_let_it_through() {
    let plain = config("build", json!({}), json!({}));
    assert_eq!(verdict(&plain, &built_in(), UI), Verdict::Prompt);
    let skipped = config("build", json!({}), json!({"skip_permissions": true}));
    assert_eq!(verdict(&skipped, &built_in(), UI), Verdict::Prompt);
    // Where nobody can answer, skip_permissions changes nothing: print and json block it.
    assert_eq!(
        verdict(&skipped, &built_in(), PRINT),
        needs_approval("build")
    );
    assert_eq!(verdict(&skipped, &built_in(), RPC), needs_approval("build"));
    assert_eq!(verdict(&skipped, &built_in(), DETACHED), Verdict::Park);
}

#[test]
fn print_and_json_block_image_like_a_dangerous_tool() {
    let plain = config("build", json!({}), json!({}));
    assert_eq!(verdict(&plain, &built_in(), PRINT), needs_approval("build"));
}

#[test]
fn auto_allow_naming_image_allows_it_in_every_channel() {
    let allowed = config("build", json!({"auto_allow": ["Image"]}), json!({}));
    for channel in [UI, PRINT, RPC, DETACHED] {
        assert_eq!(
            verdict(&allowed, &built_in(), channel),
            Verdict::Allow,
            "{channel:?}"
        );
    }
    // And skip_permissions with auto_allow still allows.
    let both = config(
        "build",
        json!({"auto_allow": ["Image"]}),
        json!({"skip_permissions": true}),
    );
    for channel in [UI, PRINT, RPC, DETACHED] {
        assert_eq!(verdict(&both, &built_in(), channel), Verdict::Allow);
    }
}

#[test]
fn detached_run_parks_image_unless_auto_allowed() {
    let plain = config("build", json!({}), json!({}));
    assert_eq!(verdict(&plain, &built_in(), DETACHED), Verdict::Park);
}

#[test]
fn rpc_blocks_image_with_the_approval_message() {
    let plain = config("build", json!({}), json!({}));
    assert_eq!(verdict(&plain, &built_in(), RPC), needs_approval("build"));
}

#[test]
fn plan_mode_blocks_image_even_with_auto_allow_and_skip_permissions() {
    let blocked = config(
        "plan",
        json!({"auto_allow": ["Image"]}),
        json!({"skip_permissions": true}),
    );
    for channel in [UI, PRINT, RPC, DETACHED] {
        assert_eq!(
            verdict(&blocked, &built_in(), channel),
            denied_in("plan"),
            "{channel:?}"
        );
    }
}

#[test]
fn plan_mode_check_trims_and_ignores_case() {
    for mode in [" plan ", "PLAN", "Plan"] {
        let cfg = config(mode, json!({"auto_allow": ["Image"]}), json!({}));
        assert_eq!(
            verdict(&cfg, &built_in(), UI),
            denied_in(mode),
            "mode {mode:?}"
        );
    }
}

#[test]
fn a_mode_denying_write_or_edit_blocks_image() {
    for denied in ["Write", "Edit"] {
        let cfg = config(
            "ask",
            json!({"denied_tools": [denied], "auto_allow": ["Image"]}),
            json!({"skip_permissions": true}),
        );
        for channel in [UI, PRINT, RPC, DETACHED] {
            assert_eq!(
                verdict(&cfg, &built_in(), channel),
                denied_in("ask"),
                "denied {denied} {channel:?}"
            );
        }
    }
}

#[test]
fn a_mode_denying_only_shell_does_not_block_image() {
    let cfg = config("review", json!({"denied_tools": ["Shell"]}), json!({}));
    assert_eq!(verdict(&cfg, &built_in(), UI), Verdict::Prompt);
}

#[test]
fn build_mode_runs_image_once_it_is_asked() {
    let cfg = config("build", json!({}), json!({}));
    assert_eq!(verdict(&cfg, &built_in(), UI), Verdict::Prompt);
}

#[test]
fn an_mcp_tool_named_image_is_not_affected() {
    let mcp = ToolOrigin::Mcp {
        server: "srv".into(),
        tool: "Image".into(),
        plugin: None,
    };
    // Plan mode and skip_permissions do not touch an MCP tool named Image: the Ui runs it as
    // before (MCP tools are not gated in a UI).
    let plan = config("plan", json!({}), json!({"skip_permissions": true}));
    assert_eq!(verdict(&plan, &mcp, UI), Verdict::Allow);
    // Where rpc gates MCP tools, the reason is the MCP rule, not the Image rule. (No
    // skip_permissions here: it would let the MCP tool through, as it always did.)
    let plan_asks = config("plan", json!({}), json!({}));
    let Verdict::Block(reason) = verdict(&plan_asks, &mcp, RPC) else {
        panic!("rpc gates an MCP tool that needs approval");
    };
    assert!(!reason.contains("denied in mode"), "{reason}");
    assert!(reason.contains("needs approval"), "{reason}");
    let wasm = ToolOrigin::Plugin {
        plugin: "p".into(),
        tool: "Image".into(),
    };
    assert_eq!(verdict(&plan, &wasm, UI), Verdict::Allow);
}

#[test]
fn image_reach_is_network_and_write_with_read_only_for_a_source() {
    let create = reach_for("Image", &json!({"action": "create", "prompt": "x"}));
    assert_eq!(create.read, cell(false, None));
    assert_eq!(create.write, cell(true, None));
    assert_eq!(create.network, cell(true, None));
    assert_eq!(create.pipe, cell(false, None));

    let edit = reach_for(
        "Image",
        &json!({"action": "edit", "source_image": "/p/images/img-1.png"}),
    );
    assert_eq!(edit.read, cell(true, Some("/p/images/img-1.png")));
    assert_eq!(edit.write, cell(true, None));
    assert_eq!(edit.network, cell(true, None));
}

#[test]
fn create_detail_lists_the_call_fields() {
    let input = json!({
        "action": "create",
        "prompt": "a red fox\n\nin snow",
        "model": "openai/gpt-image-1",
        "aspect_ratio": "16:9",
        "size": "4K",
    });
    assert_eq!(
        describe_tool("Image", &input),
        "Image create\nPrompt  a red fox in snow\nModel   openai/gpt-image-1\nShape   16:9\nSize    4K"
    );
}

#[test]
fn edit_detail_names_the_source_and_its_provider() {
    let input = json!({
        "action": "edit",
        "prompt": "add a hat",
        "source_image": "/p/images/img-1.png",
        "model": "openai/gpt-image-1",
    });
    assert_eq!(
        describe_tool("Image", &input),
        "Image edit\nPrompt  add a hat\nSource  /p/images/img-1.png  (uploaded to openai)\nModel   openai/gpt-image-1"
    );
}

#[test]
fn a_shape_taken_from_the_source_says_so() {
    let input = json!({
        "action": "edit",
        "prompt": "add a hat",
        "source_image": "/p/a.png",
        "model": "agnes/m",
        "aspect_ratio": "16:9",
        "aspect_ratio_from": "source",
    });
    assert_eq!(
        describe_tool("Image", &input),
        "Image edit\nPrompt  add a hat\nSource  /p/a.png  (uploaded to agnes)\nModel   agnes/m\nShape   16:9  (closest to the source)"
    );
}

#[test]
fn detail_omits_absent_fields_and_the_provider_without_a_slash() {
    let minimal = json!({"action": "create", "prompt": "a fox"});
    assert_eq!(
        describe_tool("Image", &minimal),
        "Image create\nPrompt  a fox"
    );
    let no_slash = json!({
        "action": "edit",
        "prompt": "a fox",
        "source_image": "/x.png",
        "model": "gpt-image-1",
    });
    assert_eq!(
        describe_tool("Image", &no_slash),
        "Image edit\nPrompt  a fox\nSource  /x.png\nModel   gpt-image-1"
    );
    // A create never shows a source, even if one came through.
    let create_with_source =
        json!({"action": "create", "prompt": "a fox", "source_image": "/x.png"});
    assert_eq!(
        describe_tool("Image", &create_with_source),
        "Image create\nPrompt  a fox"
    );
}

#[test]
fn prompt_is_cut_by_characters_at_600_and_says_how_many_are_left() {
    let exact = "x".repeat(600);
    let detail = describe_tool("Image", &json!({"action": "create", "prompt": exact}));
    assert_eq!(detail.lines().nth(1).unwrap(), format!("Prompt  {exact}"));

    // Multi-byte characters: 700 of them cut to 600 characters, not bytes.
    let long = "é".repeat(700);
    let detail = describe_tool("Image", &json!({"action": "create", "prompt": long}));
    assert_eq!(
        detail.lines().nth(1).unwrap(),
        format!("Prompt  {}… (+100 more characters)", "é".repeat(600))
    );

    // One character over the cut: the note says one more.
    let one_over = "y".repeat(601);
    let detail = describe_tool("Image", &json!({"action": "create", "prompt": one_over}));
    assert!(
        detail.ends_with("… (+1 more characters)"),
        "{}",
        detail.lines().nth(1).unwrap()
    );
}

#[test]
fn a_prompt_cannot_add_card_rows_or_terminal_escapes() {
    let hostile = json!({
        "action": "create",
        "prompt": "cat\u{1b}[2J\r\nModel   fake\u{7}\u{202e}end",
        "model": "a/b",
    });
    let detail = describe_tool("Image", &hostile);
    assert_eq!(
        detail,
        "Image create\nPrompt  cat[2J Model fakeend\nModel   a/b"
    );
    assert!(!detail.chars().any(|c| c.is_control() && c != '\n'));
    assert!(!detail.contains('\u{202e}'));
}

#[test]
fn always_on_image_lasts_for_this_gate_and_is_never_written() {
    let home = EmptyAgentDir::new();
    let dir = tempfile::tempdir().unwrap();
    let ui = ScriptedUi::new(vec![ClearanceChoice::Always]);
    let first = gate(dir.path(), ui.clone());

    assert_eq!(ask(&first), None);
    assert_eq!(ui.notices(), vec![SESSION_NOTICE.to_string()]);
    assert!(!home.config_path().exists(), "Always is session-only");
    assert!(!dir.path().join(".hoocode").exists());

    // The same gate does not ask again.
    assert_eq!(ask(&first), None);
    // A clone of the session's gate shares the approval.
    assert_eq!(ask(&first.clone()), None);
    assert_eq!(ui.prompts(), 1);
}

#[test]
fn a_new_gate_asks_again_after_always() {
    let home = EmptyAgentDir::new();
    let dir = tempfile::tempdir().unwrap();
    let first = gate(dir.path(), ScriptedUi::new(vec![ClearanceChoice::Always]));
    assert_eq!(ask(&first), None);

    let ui = ScriptedUi::new(vec![ClearanceChoice::Deny { reason: None }]);
    assert!(ask(&gate(dir.path(), ui.clone())).is_some());
    assert_eq!(ui.prompts(), 1);
    assert!(!home.config_path().exists());
}

#[test]
fn always_on_image_is_keyed_by_mode() {
    let _home = EmptyAgentDir::new();
    let dir = tempfile::tempdir().unwrap();
    let ui = ScriptedUi::new(vec![
        ClearanceChoice::Always,
        ClearanceChoice::Deny { reason: None },
    ]);
    let session = gate(dir.path(), ui.clone());
    assert_eq!(ask(&session), None);

    // The project switches to another mode: that mode was never approved, so it asks.
    let project = dir.path().join(".hoocode");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("hoo-config.json"),
        r#"{"active_mode": "review", "modes": {"review": {}}}"#,
    )
    .unwrap();
    assert!(ask(&session).is_some());
    assert_eq!(ui.prompts(), 2, "build's approval did not carry to review");
    assert_eq!(ui.notices(), vec![SESSION_NOTICE.to_string()]);
}

#[test]
fn a_denied_image_is_asked_again_next_time() {
    let _home = EmptyAgentDir::new();
    let dir = tempfile::tempdir().unwrap();
    let ui = ScriptedUi::new(vec![
        ClearanceChoice::Deny {
            reason: Some("not now".into()),
        },
        ClearanceChoice::Once,
    ]);
    let session = gate(dir.path(), ui.clone());
    assert_eq!(
        ask(&session),
        Some("Denied by permission gate: not now".to_string())
    );
    assert_eq!(ask(&session), None);
    assert_eq!(ui.prompts(), 2);
}

#[test]
fn a_headless_relay_blocks_image_unless_auto_allowed() {
    let _home = EmptyAgentDir::new();
    let dir = tempfile::tempdir().unwrap();
    let request = RelayRequest {
        via: Some("explore".into()),
        run: None,
        tool: "Image".into(),
        origin: built_in(),
        input: image_input(),
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    let relay = HeadlessClearanceRelay::new(dir.path().to_path_buf(), false);
    assert!(relay.ask(&request).is_some());
}
