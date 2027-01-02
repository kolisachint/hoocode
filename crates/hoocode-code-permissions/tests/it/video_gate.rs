//! The Video tool's gate: every create asks, "Always" is never kept, resume does not ask, and
//! the card's lines name the cost, the length and the upload.

use std::sync::{Arc, Mutex};

use hoocode_agent_types::ToolOrigin;
use hoocode_code_permissions::{
    describe_tool, evaluate, reach_for, ApprovalChannel, ClearanceChoice, ClearanceInfo,
    HooPermissionGate, PermissionUi, Verdict, GATED_TOOLS,
};
use serde_json::{json, Value};

use crate::support::EmptyAgentDir;

fn create() -> Value {
    json!({
        "action": "create", "prompt": "a red fox", "seconds": 5, "resolution": "480p",
        "aspect_ratio": "16:9", "model": "magic-hour/ltx-2.5",
    })
}

fn verdict(config: Value, input: &Value, channel: ApprovalChannel) -> Verdict {
    let cwd = tempfile::tempdir().unwrap();
    evaluate(
        config.as_object().unwrap(),
        cwd.path(),
        "Video",
        &ToolOrigin::BuiltIn,
        input,
        channel,
    )
}

#[test]
fn a_create_always_asks_and_a_resume_never_does() {
    assert!(GATED_TOOLS.contains(&"Video"));
    let build = json!({"active_mode": "build", "skip_permissions": true});
    assert_eq!(
        verdict(build.clone(), &create(), ApprovalChannel::Ui),
        Verdict::Prompt
    );
    let resume = json!({"action": "resume", "video": "vid-1"});
    for channel in [
        ApprovalChannel::Ui,
        ApprovalChannel::Headless { fail_closed: true },
    ] {
        assert_eq!(verdict(build.clone(), &resume, channel), Verdict::Allow);
    }
    assert!(matches!(
        verdict(
            json!({"active_mode": "build"}),
            &create(),
            ApprovalChannel::Headless { fail_closed: true }
        ),
        Verdict::Block(_)
    ));
    // Plan mode blocks both.
    for input in [create(), resume] {
        let plan = json!({"active_mode": "plan", "modes": {"plan": {"denied_tools": ["Write"]}}});
        let Verdict::Block(reason) = verdict(plan, &input, ApprovalChannel::Ui) else {
            panic!("plan mode blocks Video");
        };
        assert!(reason.contains("\"Video\" is denied"), "{reason}");
    }
}

struct AlwaysUi(Mutex<usize>);

impl PermissionUi for AlwaysUi {
    fn select(&self, _: &str, _: &[&str]) -> Option<String> {
        None
    }

    fn notify(&self, _: &str) {}

    fn select_clearance(&self, _: &ClearanceInfo) -> ClearanceChoice {
        *self.0.lock().unwrap() += 1;
        ClearanceChoice::Always
    }
}

#[test]
fn always_is_not_kept_for_video() {
    let home = EmptyAgentDir::new();
    let dir = tempfile::tempdir().unwrap();
    let ui = Arc::new(AlwaysUi(Mutex::new(0)));
    let gate = HooPermissionGate::new(
        dir.path().to_path_buf(),
        ApprovalChannel::Ui,
        Some(ui.clone()),
    );
    for _ in 0..3 {
        assert_eq!(
            gate.check_call("Video", &ToolOrigin::BuiltIn, &create()),
            None
        );
    }
    assert_eq!(*ui.0.lock().unwrap(), 3, "each create asked");
    assert!(!home.config_path().exists(), "nothing was written");
}

#[test]
fn the_card_names_the_length_the_cost_and_the_upload() {
    let text = describe_tool("Video", &create());
    assert_eq!(
        text,
        "Video create\nPrompt  a red fox\nModel   magic-hour/ltx-2.5\nMade    5 s, 480p, 16:9, no sound\nCost    unknown (the provider gave no estimate)"
    );
    let mut input = create();
    input["source_image"] = json!("/s/images/img-1.png");
    input["estimate"] = json!("120 credits");
    input.as_object_mut().unwrap().remove("aspect_ratio");
    let text = describe_tool("Video", &input);
    assert!(
        text.contains("Source  /s/images/img-1.png  (uploaded to magic-hour)"),
        "{text}"
    );
    assert!(
        text.contains("480p, the source's shape, no sound"),
        "{text}"
    );
    assert!(
        text.contains("Cost    about 120 credits (the provider's estimate)"),
        "{text}"
    );
    let reach = reach_for("Video", &input);
    assert!(reach.network.on && reach.write.on && reach.read.on);
}
