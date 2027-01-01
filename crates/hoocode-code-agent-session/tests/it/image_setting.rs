#![allow(clippy::disallowed_methods)] // test code: #[tokio::test] expands to a runtime builder
//! The built-in `Image` tool follows `enableImage` at every activation: startup, `/reload`, and a
//! live toggle. Off, it is in neither the schema nor the system prompt.

use crate::common::{text_result, tool, Harness, HarnessOptions};
use hoocode_code_tool_api::ToolDefinition;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const IMAGE_SNIPPET: &str = "Make and edit images in the background";

/// A built-in `Image` tool with a prompt snippet, so the prompt lists it when it is active.
fn image_tool() -> ToolDefinition {
    let mut t = tool("Image", |_| text_result("queued"));
    t.prompt_snippet = Some(IMAGE_SNIPPET.into());
    t
}

fn image_harness(enabled: bool) -> Harness {
    let mut settings = serde_json::Map::new();
    settings.insert("enableImage".into(), enabled.into());
    Harness::new(HarnessOptions {
        settings,
        custom_tools: vec![image_tool()],
        ..Default::default()
    })
}

fn image_listed_in_prompt(h: &Harness) -> bool {
    h.session.system_prompt().contains(IMAGE_SNIPPET)
}

#[test]
fn off_at_start_keeps_image_out_of_the_schema_and_the_prompt() {
    let h = image_harness(false);
    assert!(h.session.get_tool_definition("Image").is_some());
    assert!(!h.session.get_active_tool_names().contains(&"Image".into()));
    assert!(!h.session.agent_tools().0.iter().any(|t| t.name == "Image"));
    assert!(!image_listed_in_prompt(&h));
}

#[test]
fn on_at_start_puts_image_in_the_schema_and_the_prompt() {
    let h = image_harness(true);
    assert!(h.session.get_active_tool_names().contains(&"Image".into()));
    assert!(h.session.agent_tools().0.iter().any(|t| t.name == "Image"));
    assert!(image_listed_in_prompt(&h));
}

#[test]
fn a_plugin_tool_named_image_is_not_held_back() {
    let mut plugin = image_tool();
    plugin.origin = hoocode_code_tool_api::ToolOrigin::Plugin {
        plugin: "acme".into(),
        tool: "Image".into(),
    };
    let h = Harness::new(HarnessOptions {
        custom_tools: vec![plugin],
        ..Default::default()
    });
    assert!(h.session.get_active_tool_names().contains(&"Image".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn reload_while_off_keeps_image_off() {
    let h = image_harness(false);
    h.session.reload().await;
    assert!(!h.session.get_active_tool_names().contains(&"Image".into()));
    assert!(!image_listed_in_prompt(&h));
}

#[tokio::test(flavor = "multi_thread")]
async fn reload_while_on_keeps_image_on() {
    let h = image_harness(true);
    h.session.reload().await;
    assert!(h.session.get_active_tool_names().contains(&"Image".into()));
}

#[test]
fn toggled_on_then_off_live_follows_the_setting() {
    let h = image_harness(false);
    let mut active = h.session.get_active_tool_names();
    h.session.settings().set_enable_image(true);
    active.push("Image".into());
    h.session.set_active_tools_by_name(&active);
    assert!(h.session.get_active_tool_names().contains(&"Image".into()));
    assert!(image_listed_in_prompt(&h));

    h.session.settings().set_enable_image(false);
    // Even a caller that still names it (the old list) gets it dropped.
    h.session.set_active_tools_by_name(&active);
    assert!(!h.session.get_active_tool_names().contains(&"Image".into()));
    assert!(!h.session.agent_tools().0.iter().any(|t| t.name == "Image"));
    assert!(!image_listed_in_prompt(&h));
}

#[test]
fn a_mode_or_flag_list_naming_image_is_held_back_while_off() {
    let h = image_harness(false);
    h.session
        .set_active_tools_by_name(&["Image".into(), "Read".into()]);
    assert!(!h.session.get_active_tool_names().contains(&"Image".into()));
}

#[test]
fn video_follows_enable_video() {
    let video = tool("Video", |_| text_result("queued"));
    let h = Harness::new(HarnessOptions {
        custom_tools: vec![video],
        ..Default::default()
    });
    let active = h.session.get_active_tool_names();
    assert!(active.contains(&"Video".into()), "on by default");
    h.session.settings().set_enable_video(false);
    h.session.set_active_tools_by_name(&active);
    assert!(!h.session.get_active_tool_names().contains(&"Video".into()));
}

/// With no model to use, the tool costs nothing. It joins at the next prompt after a login.
#[test]
fn image_waits_for_a_model() {
    let h = image_harness(true);
    let logged_in = Arc::new(AtomicBool::new(false));
    let ready = logged_in.clone();
    h.session
        .set_media_ready(Arc::new(move |_| ready.load(Ordering::SeqCst)));
    let active = || h.session.get_active_tool_names().contains(&"Image".into());
    assert!(!active());
    assert!(!image_listed_in_prompt(&h));
    // Another change to the active tools does not lose the wait.
    h.session
        .set_active_tools_by_name(&h.session.get_active_tool_names());
    h.session.refresh_plugins();
    assert!(!active());

    logged_in.store(true, Ordering::SeqCst);
    h.session.refresh_plugins();
    assert!(active());
    assert!(image_listed_in_prompt(&h));
}

#[test]
fn set_model_refuses_a_video_model() {
    let h = image_harness(false);
    let video = hoocode_ai_models::get_model("magic-hour", "ltx-2.5")
        .expect("the catalog row")
        .clone();
    let err = h.session.set_model(video).unwrap_err().to_string();
    assert!(err.contains("cannot be the chat model"), "{err}");
}
