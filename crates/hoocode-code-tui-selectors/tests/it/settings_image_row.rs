//! The built-in `Image` tool is a row of the Tools pane, not a top-level row.
//! Its value is `enableImage`, its detail names the model tagged in
//! `scopedModels` (or says none is set), and a toggle emits
//! `ToolEnabled { name: "Image" }`, which the host routes to the image flow.

use std::cell::RefCell;
use std::rc::Rc;

use hoocode_code_tui_selectors::settings_selector::{
    submenu_list, DoneSlot, SettingsChange, SettingsConfig, SettingsSelectorComponent,
    ToolToggleInfo,
};
use hoocode_tui_components::SettingsList;
use hoocode_tui_render::golden::render_golden;
use hoocode_tui_render::{assert_golden, Component, ComponentHandle};

use crate::support::{lock, strip};

/// Raw input for moving down, the app's arrow sequence.
const DOWN: &str = "\x1b[B";

fn ignore(_: SettingsChange) {}

fn config(image_on: bool, image_model: Option<&str>) -> SettingsConfig {
    SettingsConfig {
        tools: vec![
            ToolToggleInfo {
                name: "Read".into(),
                enabled: true,
                tokens: Some(162),
            },
            ToolToggleInfo {
                name: "Image".into(),
                enabled: image_on,
                tokens: Some(612),
            },
        ],
        image_model: image_model.map(str::to_string),
        video_model: None,
        tips_enabled: false,
        ..SettingsConfig::default()
    }
}

/// The Tools submenu a top-level row opens: its handle and its list.
fn tools_pane(pane: &SettingsSelectorComponent) -> (ComponentHandle, Rc<RefCell<SettingsList>>) {
    let list = pane.settings_list();
    let handle = {
        let list = list.borrow();
        let item = list
            .items()
            .iter()
            .find(|i| i.id == "tools")
            .expect("tools");
        let slot: DoneSlot = Rc::default();
        (item.submenu.as_ref().expect("a submenu"))(&item.current_value, slot)
    };
    let tools = submenu_list(&handle).expect("a settings-list submenu");
    (handle, tools)
}

/// The Image row's facts, copied out of the list.
struct ImageRow {
    label: String,
    current_value: String,
    value_suffix: Option<String>,
    description: Option<String>,
}

fn image_row(tools: &SettingsList) -> ImageRow {
    let item = tools
        .items()
        .iter()
        .find(|i| i.id == "Image")
        .expect("an Image row in the Tools pane");
    ImageRow {
        label: item.label.clone(),
        current_value: item.current_value.clone(),
        value_suffix: item.value_suffix.clone(),
        description: item.description.clone(),
    }
}

#[test]
fn the_tools_pane_lists_image_with_its_enable_image_value() {
    let _g = lock();
    for (on, value) in [(true, "on"), (false, "off")] {
        let pane = SettingsSelectorComponent::new(config(on, None), ignore);
        let (_handle, tools) = tools_pane(&pane);
        let row = image_row(&tools.borrow());
        assert_eq!(row.label, "Image");
        assert_eq!(row.current_value, value);
        assert_eq!(row.value_suffix.as_deref(), Some("612 tok/turn"));
    }
}

#[test]
fn the_tools_summary_counts_image_when_it_is_off() {
    let _g = lock();
    let pane = SettingsSelectorComponent::new(config(false, None), ignore);
    let list = pane.settings_list();
    let summary = list
        .borrow()
        .items()
        .iter()
        .find(|i| i.id == "tools")
        .expect("tools")
        .current_value
        .clone();
    assert_eq!(summary, "1 on · 1 off");
}

#[test]
fn there_is_no_top_level_image_row() {
    let _g = lock();
    let pane = SettingsSelectorComponent::new(config(true, None), ignore);
    let list = pane.settings_list();
    let list = list.borrow();
    assert!(!list.items().iter().any(|i| i.id == "image"));
    assert!(!list.items().iter().any(|i| i.label == "Image"));
}

#[test]
fn toggling_image_in_the_tools_pane_emits_the_tool_change() {
    let _g = lock();
    let changes: Rc<RefCell<Vec<SettingsChange>>> = Rc::default();
    let sink = changes.clone();
    let pane = SettingsSelectorComponent::new(config(false, None), move |change| {
        sink.borrow_mut().push(change)
    });
    let (_handle, tools) = tools_pane(&pane);
    tools.borrow_mut().emit_change("Image", "on");
    tools.borrow_mut().emit_change("Image", "off");
    assert_eq!(
        *changes.borrow(),
        [
            SettingsChange::ToolEnabled {
                name: "Image".into(),
                enabled: true,
            },
            SettingsChange::ToolEnabled {
                name: "Image".into(),
                enabled: false,
            },
        ]
    );
}

#[test]
fn the_image_detail_names_the_tagged_model() {
    let _g = lock();
    let pane =
        SettingsSelectorComponent::new(config(false, Some("openai-codex/gpt-6-luna")), ignore);
    let (_handle, tools) = tools_pane(&pane);
    let description = image_row(&tools.borrow()).description.expect("a detail");
    assert_eq!(
        description,
        "Let the model create and edit images. Each image asks first.\n\
         Model: openai-codex/gpt-6-luna. Change it in /model, Pictures."
    );
}

#[test]
fn the_image_detail_says_that_no_login_can_make_images() {
    let _g = lock();
    let pane = SettingsSelectorComponent::new(config(false, None), ignore);
    let (_handle, tools) = tools_pane(&pane);
    let description = image_row(&tools.borrow()).description.expect("a detail");
    assert_eq!(
        description,
        "Let the model create and edit images. Each image asks first.\n\
         No login can make images yet: use /login to add one."
    );
}

#[test]
fn the_image_detail_carries_the_project_pinned_note() {
    let _g = lock();
    let pane = SettingsSelectorComponent::new(
        SettingsConfig {
            project_pinned_settings: vec!["enableImage".into()],
            ..config(false, None)
        },
        ignore,
    );
    let (_handle, tools) = tools_pane(&pane);
    let description = image_row(&tools.borrow()).description.expect("a detail");
    assert!(
        description.contains("sets enableImage, which overrides this row at once."),
        "{description}"
    );
}

/// A search for `image` finds the tool inside Tools, and space turns it on there:
/// the change, the Tools row's summary and the Tools pane all follow.
#[test]
fn a_search_for_image_finds_the_tool_and_space_turns_it_on() {
    let _g = lock();
    let changes = Rc::new(RefCell::new(Vec::new()));
    let sink = changes.clone();
    let mut pane = SettingsSelectorComponent::new(config(false, None), move |change| {
        sink.borrow_mut().push(change)
    });
    for key in ["i", "m", "a", "g", "e"] {
        pane.handle_input(key);
    }
    for width in [100, 60] {
        let name = format!("settings_search_image_{width}");
        assert_golden!(&name, render_golden(&mut pane, width));
    }
    let list = pane.settings_list();
    let at = list
        .borrow()
        .filtered_items()
        .iter()
        .position(|i| i.label == "Tools › Image")
        .expect("the tool, by its group");
    for _ in 0..at {
        pane.handle_input(DOWN);
    }
    pane.handle_input(" ");
    assert_eq!(
        *changes.borrow(),
        [SettingsChange::ToolEnabled {
            name: "Image".into(),
            enabled: true
        }]
    );
    let (_handle, tools) = tools_pane(&pane);
    assert_eq!(image_row(&tools.borrow()).current_value, "on");
}

/// Toggle Image in the Tools submenu, close it with Esc, reopen it: Image and
/// the Tools row's summary show the new value.
#[test]
fn image_toggled_in_the_tools_pane_holds_when_it_reopens() {
    let _g = lock();
    let mut pane = SettingsSelectorComponent::new(config(false, None), ignore);
    let list = pane.settings_list();
    pane.handle_input("\r");
    let submenu = list.borrow().open_submenu().expect("the Tools submenu");
    submenu_list(&submenu)
        .expect("a settings list")
        .borrow_mut()
        .emit_change("Image", "on");
    pane.handle_input("\x1b");
    assert!(list.borrow().open_submenu().is_none());
    assert!(rendered(&mut pane).contains("2 on"), "summary not updated");
    pane.handle_input("\r");
    let submenu = list.borrow().open_submenu().expect("reopened");
    let tools = submenu_list(&submenu).expect("a settings list");
    assert_eq!(image_row(&tools.borrow()).current_value, "on");
}

fn rendered(pane: &mut SettingsSelectorComponent) -> String {
    strip(&pane.render(100))
}

#[test]
fn the_image_category_has_its_new_name_and_block_images_its_new_text() {
    let _g = lock();
    let pane = SettingsSelectorComponent::new(config(false, None), ignore);
    let list = pane.settings_list();
    let list = list.borrow();
    let category = list
        .items()
        .iter()
        .find(|i| i.id == "cat-images")
        .expect("the images category");
    assert_eq!(category.label, "Image display");
    assert_eq!(
        category.description.as_deref(),
        Some("Show images in the terminal, and resize or block images in the chat.")
    );
    let slot: DoneSlot = Rc::default();
    let handle = (category.submenu.as_ref().expect("a submenu"))(&category.current_value, slot);
    let inner = submenu_list(&handle).expect("a settings-list submenu");
    let inner = inner.borrow();
    let block = inner
        .items()
        .iter()
        .find(|i| i.id == "block-images")
        .and_then(|i| i.description.clone())
        .expect("block-images");
    assert_eq!(
        block,
        "Keep images in the chat from being sent to the model. An Image tool edit still uploads its source, after you approve it."
    );
}

/// The Tools pane with Image selected, as the user sees it after moving to it.
#[test]
fn settings_tools_image_100() {
    let _g = lock();
    let pane =
        SettingsSelectorComponent::new(config(false, Some("openai-codex/gpt-6-luna")), ignore);
    let (handle, tools) = tools_pane(&pane);
    let index = tools
        .borrow()
        .items()
        .iter()
        .position(|i| i.id == "Image")
        .expect("an Image row");
    for _ in 0..index {
        handle.borrow_mut().handle_input(DOWN);
    }
    let rendered = render_golden(&mut *handle.borrow_mut(), 100);
    let text = rendered.split("--- styles ---").next().unwrap_or_default();
    assert!(text.contains("Image"), "missing the Image row in\n{text}");
    assert!(
        text.contains("openai-codex/gpt-6-luna") && text.contains("Change it in /model"),
        "missing the model in\n{text}"
    );
    assert_golden!("settings_tools_image_100", rendered);
}
