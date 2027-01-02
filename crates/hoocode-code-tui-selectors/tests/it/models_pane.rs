//! The `/model` pane (one row for each kind of work) and the picker of a row.

use std::collections::{HashMap, HashSet};

use hoocode_ai_types::Model;
use hoocode_code_settings::Job;
use hoocode_code_tui_selectors::model_selector::{
    ModelSelectorComponent, ModelSelectorEvent, PickFor,
};
use hoocode_code_tui_selectors::models_pane::{
    next_effort, ModelsPane, ModelsPaneEvent, RowModel, Work,
};
use hoocode_tui_render::assert_golden;
use hoocode_tui_render::golden::render_golden;
use hoocode_tui_render::Component;
use serde_json::json;

use crate::support::{lock, look, strip, Look};

fn set(id: &str, effort: Option<&str>) -> RowModel {
    RowModel::Set {
        id: id.into(),
        effort: effort.map(String::from),
    }
}

/// The approved drawing, with a picture model found by hoocode.
fn rows() -> Vec<(Work, RowModel)> {
    let models = [
        set("muse-ember-1.1", Some("medium")),
        RowModel::SameAsMain,
        RowModel::LoggedOut("glm-5.2".into()),
        set("kimi-k3", Some("high")),
        RowModel::Found("grok-4.7".into()),
        RowModel::None {
            hint: "set one to turn video on".into(),
        },
    ];
    Work::ALL.into_iter().zip(models).collect()
}

fn at(work: Work) -> ModelsPane {
    ModelsPane::new(rows(), work)
}

#[test]
fn models_pane_goldens() {
    let _g = lock();
    for width in [100, 60] {
        let name = format!("models_pane_{width}");
        assert_golden!(&name, render_golden(&mut at(Work::Agent(Job::Hard)), width));
    }
    look(Look::Mono);
    assert_golden!(
        "models_pane_mono_60",
        render_golden(&mut at(Work::Main), 60)
    );
}

#[test]
fn a_row_offers_only_what_it_can_do() {
    let _g = lock();
    let hint = |work| {
        let shown = strip(&at(work).render(100));
        shown
            .lines()
            .rfind(|l| l.contains("enter change"))
            .expect("a hint row")
            .to_string()
    };
    let main = hint(Work::Main);
    assert!(main.contains("e effort") && !main.contains("x "), "{main}");
    let same = hint(Work::Agent(Job::LookUp));
    assert!(!same.contains("effort") && !same.contains("same"), "{same}");
    let hard = hint(Work::Agent(Job::Hard));
    assert!(hard.contains("e effort · x same as main"), "{hard}");
    let found = hint(Work::Picture);
    assert!(
        !found.contains("x "),
        "nothing of theirs to forget: {found}"
    );
}

#[test]
fn the_keys_name_the_row_they_act_on() {
    let _g = lock();
    let hard = Work::Agent(Job::Hard);
    let mut pane = at(hard);
    for key in ["\r", "e", "x", "\x1b"] {
        pane.handle_input(key);
    }
    assert_eq!(
        pane.take_events(),
        vec![
            ModelsPaneEvent::Change(hard),
            ModelsPaneEvent::Effort(hard),
            ModelsPaneEvent::Reset(hard),
            ModelsPaneEvent::Close,
        ]
    );
    // A row on the main chat's model has no effort and nothing to forget.
    let mut pane = at(Work::Agent(Job::LookUp));
    pane.handle_input("e");
    pane.handle_input("x");
    assert!(pane.take_events().is_empty());
    pane.handle_input("\x1b[A");
    pane.handle_input("\r");
    assert_eq!(
        pane.take_events(),
        vec![ModelsPaneEvent::Change(Work::Main)]
    );
}

fn model(provider: &str, id: &str) -> Model {
    serde_json::from_value(json!({
        "id": id, "name": id, "api": "openai-completions", "provider": provider,
        "baseUrl": "https://example.test", "reasoning": true, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 8192,
    }))
    .unwrap()
}

/// The picker of the Pictures row.
fn pictures() -> ModelSelectorComponent {
    let models = vec![
        model(
            "cloudflare-workers-ai",
            "@cf/black-forest-labs/flux-2-klein-4b",
        ),
        model("opencode-go", "gpt-6-luna"),
        model("opencode-go", "grok-4.7"),
    ];
    let facts = HashMap::from([
        ("opencode-go/grok-4.7".into(), "create, edit".into()),
        ("opencode-go/gpt-6-luna".into(), "create".into()),
        (
            "cloudflare-workers-ai/@cf/black-forest-labs/flux-2-klein-4b".into(),
            "create, edit".into(),
        ),
    ]);
    ModelSelectorComponent::new(Some(models[2].clone()), Ok(models), None, None).for_row(PickFor {
        row: "Pictures".into(),
        can: "can make pictures".into(),
        facts,
        logged_out: HashSet::from([
            "cloudflare-workers-ai/@cf/black-forest-labs/flux-2-klein-4b".into(),
        ]),
    })
}

#[test]
fn pictures_picker_goldens() {
    let _g = lock();
    for width in [100, 60] {
        let name = format!("models_pick_pictures_{width}");
        assert_golden!(&name, render_golden(&mut pictures(), width));
    }
}

#[test]
fn the_pictures_picker_opens_on_the_model_in_use_and_lists_missing_logins_last() {
    let _g = lock();
    let mut picker = pictures();
    picker.handle_input("\x1b[6~");
    picker.handle_input("\r");
    picker.handle_input("grok");
    picker.handle_input("\r");
    let picked: Vec<String> = picker
        .take_events()
        .into_iter()
        .filter_map(|e| match e {
            ModelSelectorEvent::Select(m) => Some(m.id),
            ModelSelectorEvent::Cancel => None,
        })
        .collect();
    assert_eq!(
        picked,
        ["@cf/black-forest-labs/flux-2-klein-4b", "grok-4.7"],
        "a missing login can be picked: it is asked for then"
    );
}

#[test]
fn effort_steps_through_the_levels_then_unsets() {
    let m = model("faux", "faux-1");
    let first = next_effort(None, &m).expect("a first level");
    let mut seen = vec![first.clone()];
    while let Some(next) = next_effort(seen.last().map(String::as_str), &m) {
        seen.push(next);
    }
    assert!(seen.len() > 2, "{seen:?}");
    // A level the model does not have starts the cycle again.
    assert_eq!(next_effort(Some("no-such-level"), &m), Some(first));
}
