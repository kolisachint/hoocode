//! Component golden: the `/scoped-models` picker with its effort and category
//! columns, at 100 and 80 columns. Accept a deliberate change with
//! `UPDATE_GOLDENS=1 cargo test -p hoocode-code-tui-selectors scoped_models`.

use hoocode_ai_types::Model;
use hoocode_code_settings::{ImageUse, ModelCategoryName, ScopedModel};
use hoocode_code_tui_keybindings::format_key_text;
use hoocode_code_tui_selectors::scoped_models_selector::ScopedModelsSelectorComponent;
use hoocode_tui_render::assert_golden;
use hoocode_tui_render::golden::render_golden;
use serde_json::json;

use crate::support::{lock, look, Look};

fn model(provider: &str, id: &str, name: &str) -> Model {
    serde_json::from_value(json!({
        "id": id, "name": name, "api": "openai-completions", "provider": provider,
        "baseUrl": "https://example.test", "reasoning": true, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 8192,
    }))
    .unwrap()
}

/// Two scoped models with different columns set, and one model left out.
fn fixture() -> (Vec<Model>, Vec<ScopedModel>) {
    let models = vec![
        model("openai", "gpt-5-mini", "GPT-5 mini"),
        model("anthropic", "claude-haiku-5-5", "Claude Haiku 5.5"),
        model("openai", "gpt-5", "GPT-5"),
    ];
    let scoped = vec![
        ScopedModel {
            model: "anthropic/claude-haiku-5-5".into(),
            effort: Some("low".into()),
            category: Some(ModelCategoryName::Cheap),
            alias: Some("haiku".into()),
            image: None,
            video: None,
        },
        ScopedModel {
            model: "openai/gpt-5-mini".into(),
            effort: None,
            category: Some(ModelCategoryName::Standard),
            alias: None,
            image: None,
            video: None,
        },
    ];
    (models, scoped)
}

/// Every platform checks the rows, columns and hints. The goldens are recorded
/// on Linux: on macOS `alt` prints as `option`, which widens and rewraps the
/// hint lines (see `format_key_text`), so the byte comparison runs elsewhere.
fn check(name: &str, width: u16) {
    let (models, scoped) = fixture();
    let mut selector = ScopedModelsSelectorComponent::new(models, Some(scoped));
    let rendered = render_golden(&mut selector, width);
    {
        let text = rendered.split("--- styles ---").next().unwrap_or_default();
        let rows: Vec<Vec<&str>> = text
            .lines()
            .map(|l| {
                l.trim_matches(|c| c == '│' || c == ' ')
                    .split_whitespace()
                    .collect()
            })
            .collect();
        for row in [
            vec!["›", "●", "claude-haiku-5-5", "anthropic", "·", "on"],
            vec!["●", "gpt-5-mini", "openai", "·", "on"],
            vec!["○", "gpt-5", "openai", "·", "off"],
        ] {
            assert!(
                rows.iter().any(|r| r.starts_with(&row)),
                "{name}: missing row {row:?} in\n{text}"
            );
        }
        assert!(
            text.contains("effort low · cheap"),
            "{name}: missing the selected row's facts in\n{text}"
        );
        // The hint row shows the category key from the keymap, as its second
        // of four items (then `f1 more`).
        let hint = format!("{} category", format_key_text("c", false));
        assert!(
            text.contains(&hint),
            "{name}: missing hint {hint:?} in\n{text}"
        );
    }
    if !cfg!(target_os = "macos") {
        assert_golden!(name, rendered);
    }
}

#[test]
fn scoped_models_picker_100() {
    let _g = lock();
    check("scoped_models_picker_100", 100);
}

#[test]
fn scoped_models_picker_80() {
    let _g = lock();
    check("scoped_models_picker_80", 80);
}

#[test]
fn scoped_models_picker_light_100() {
    let _g = lock();
    look(Look::Light);
    check("scoped_models_picker_light_100", 100);
}

#[test]
fn scoped_models_picker_mono_100() {
    let _g = lock();
    look(Look::Mono);
    check("scoped_models_picker_mono_100", 100);
}

/// A verified model that is on (`text + image`), a tagged one that is off
/// (`image model only`), and an unverified one with no fact.
fn image_fixture() -> (Vec<Model>, Vec<ScopedModel>) {
    let models = vec![
        model("openai-codex", "gpt-6-luna", "GPT-6 Luna"),
        model("opencode-go", "grok-4.7", "Grok 4.7"),
        model("openai", "gpt-5", "GPT-5"),
    ];
    let scoped = vec![
        ScopedModel {
            model: "opencode-go/grok-4.7".into(),
            effort: None,
            category: None,
            alias: None,
            image: None,
            video: None,
        },
        ScopedModel {
            model: "openai-codex/gpt-6-luna".into(),
            effort: None,
            category: None,
            alias: None,
            image: Some(ImageUse::Only),
            video: None,
        },
    ];
    (models, scoped)
}

/// Unlike [`check`], this runs on macOS too: its hint row has no `alt` key
/// (the reason [`check`] skips there), so the bytes match on every platform.
fn check_image(name: &str, width: u16) {
    let (models, scoped) = image_fixture();
    let mut selector = ScopedModelsSelectorComponent::new(models, Some(scoped));
    let rendered = render_golden(&mut selector, width);
    assert_golden!(name, rendered);
}

#[test]
fn scoped_models_picker_image_100() {
    let _g = lock();
    check_image("scoped_models_picker_image_100", 100);
}

/// The narrow width: the row's fact must still read, or drop as the last part.
#[test]
fn scoped_models_picker_image_60() {
    let _g = lock();
    check_image("scoped_models_picker_image_60", 60);
}
