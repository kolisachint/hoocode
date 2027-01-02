//! The model of an agent (`select_model`): the one the person chose for its
//! kind of work, else the main chat's.

use hoocode_ai_types::{Model, ThinkingLevel};
use hoocode_code_models::{clamp_effort, resolve_scoped_models, ResolvedScoped};
use hoocode_code_settings::{ModelCategoryName, ScopedModel};
use hoocode_code_subagents::instance::{
    current_scope, scoped_models_override_active, scoped_models_override_flag,
    set_scoped_models_override,
};
use hoocode_code_subagents::model_categories::{select_model, ModelRequest};
use hoocode_code_subagents::tools::create_task_tool_definition;
use serde_json::json;

fn model(provider: &str, id: &str, reasoning: bool, price: f64) -> Model {
    serde_json::from_value(json!({
        "id": id, "name": id, "api": "anthropic-messages", "provider": provider,
        "baseUrl": "https://example.test", "reasoning": reasoning, "input": ["text"],
        "cost": {"input": price, "output": price, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 8192,
    }))
    .unwrap()
}

/// By combined price: tiny(1) < mid(6) < big(30); `solo` is another provider.
fn available() -> Vec<Model> {
    vec![
        model("acme", "tiny", false, 0.5),
        model("acme", "mid", false, 3.0),
        model("acme", "big", true, 15.0),
        model("other", "solo", false, 1.0),
    ]
}

fn entry(
    model: &str,
    category: Option<ModelCategoryName>,
    alias: Option<&str>,
    effort: Option<&str>,
) -> ScopedModel {
    ScopedModel {
        model: model.into(),
        effort: effort.map(String::from),
        category,
        alias: alias.map(String::from),
        image: None,
        video: None,
    }
}

fn scope(entries: &[ScopedModel]) -> Vec<ResolvedScoped> {
    resolve_scoped_models(entries, &available())
}

fn req(ask: Option<&str>, pin: Option<&str>, inherited: Option<&str>) -> ModelRequest {
    ModelRequest {
        ask: ask.map(String::from),
        effort: None,
        pin: pin.map(String::from),
        inherited: inherited.map(String::from),
        tier_base: None,
    }
}

fn pick(
    request: &ModelRequest,
    scoped: &[ResolvedScoped],
) -> hoocode_code_subagents::model_categories::ModelSelection {
    select_model(request, &available(), scoped)
}

// --- schema ----------------------------------------------------------------

#[test]
fn the_agent_schema_has_model_and_effort_and_no_complexity() {
    let dir = tempfile::tempdir().unwrap();
    let tool = create_task_tool_definition(dir.path());
    let props = tool.parameters["properties"].as_object().unwrap();
    assert!(props.contains_key("model"));
    assert!(props.contains_key("effort"));
    assert!(
        !props.contains_key("complexity"),
        "complexity is removed, not aliased"
    );
    assert_eq!(
        props["effort"]["enum"],
        json!(["off", "minimal", "low", "medium", "high", "xhigh", "max"])
    );
}

// --- jobs ---------------------------------------------------------------------

/// Look-ups on tiny, hard problems on big. Nothing is set for building.
fn two_jobs() -> Vec<ResolvedScoped> {
    scope(&[
        entry(
            "acme/tiny",
            Some(ModelCategoryName::Fast),
            Some("quick"),
            None,
        ),
        entry(
            "acme/big",
            Some(ModelCategoryName::Capable),
            None,
            Some("high"),
        ),
    ])
}

fn ran_on(request: &ModelRequest, scoped: &[ResolvedScoped]) -> String {
    pick(request, scoped).model.unwrap_or_default()
}

#[test]
fn an_agent_runs_on_the_model_of_its_job() {
    let scoped = two_jobs();
    let main = Some("acme/mid");
    for (job, model) in [
        ("look-up", "acme/tiny"),
        ("build", "acme/mid"),
        ("hard", "acme/big"),
        // The names from before mean the same jobs.
        ("cheap", "acme/tiny"),
        ("fast", "acme/tiny"),
        ("standard", "acme/mid"),
        ("capable", "acme/big"),
    ] {
        assert_eq!(
            ran_on(&req(Some(job), None, main), &scoped),
            model,
            "ask {job}"
        );
        assert_eq!(
            ran_on(&req(None, Some(job), main), &scoped),
            model,
            "pin {job}"
        );
        assert_eq!(pick(&req(Some(job), None, main), &scoped).note, None);
    }
}

/// With only the main model set, every agent runs on it: nothing is picked by price.
#[test]
fn a_job_without_a_model_is_the_main_chats() {
    for job in ["look-up", "build", "hard", "fast", "capable"] {
        for main in ["acme/mid", "other/solo"] {
            assert_eq!(ran_on(&req(Some(job), None, Some(main)), &[]), main);
            assert_eq!(ran_on(&req(None, Some(job), Some(main)), &[]), main);
        }
    }
    // A list of models with no jobs (`--models`) gives no job one either.
    let list = scope(&[
        entry("acme/tiny", None, None, None),
        entry("acme/big", None, None, None),
    ]);
    assert_eq!(
        ran_on(&req(Some("look-up"), None, Some("acme/big")), &list),
        "acme/big"
    );
}

#[test]
fn what_is_asked_for_beats_the_agents_own_job() {
    let request = req(Some("hard"), Some("look-up"), Some("acme/mid"));
    assert_eq!(ran_on(&request, &two_jobs()), "acme/big");
}

#[test]
fn the_first_model_of_a_job_is_the_one_used() {
    let scoped = scope(&[
        entry("acme/mid", Some(ModelCategoryName::Cheap), None, None),
        entry("acme/tiny", Some(ModelCategoryName::Fast), None, None),
    ]);
    assert_eq!(
        ran_on(&req(Some("look-up"), None, None), &scoped),
        "acme/mid"
    );
}

// --- names -------------------------------------------------------------------------

#[test]
fn a_chosen_model_can_be_named() {
    let scoped = two_jobs();
    for name in ["quick", "tiny", "acme/tiny"] {
        let s = pick(&req(Some(name), None, Some("acme/mid")), &scoped);
        assert_eq!(s.model.as_deref(), Some("acme/tiny"), "{name}");
        assert_eq!(s.alias.as_deref(), Some("quick"));
        assert_eq!(s.note, None);
    }
    for name in ["mid", "acme/mid"] {
        assert_eq!(
            ran_on(&req(Some(name), None, Some("acme/mid")), &scoped),
            "acme/mid"
        );
    }
}

/// A name that the person did not choose never runs, and never stops the run.
#[test]
fn any_other_name_goes_to_the_main_chats_model_and_says_so() {
    for scoped in [Vec::new(), two_jobs()] {
        for name in ["other/solo", "gpt-5.4-pro", "fastt"] {
            let s = pick(&req(Some(name), None, Some("acme/mid")), &scoped);
            assert_eq!(s.model.as_deref(), Some("acme/mid"), "{name}");
            let note = s.note.expect("a note");
            assert!(note.contains(name), "{note}");
            // The agent's own job still counts.
            let s = pick(&req(Some(name), Some("hard"), Some("acme/mid")), &scoped);
            let hard = if scoped.is_empty() {
                "acme/mid"
            } else {
                "acme/big"
            };
            assert_eq!(s.model.as_deref(), Some(hard), "{name}");
        }
    }
}

#[test]
fn an_agent_file_may_name_a_model_when_none_were_chosen() {
    assert_eq!(
        ran_on(&req(None, Some("acme/big"), Some("other/solo")), &[]),
        "acme/big"
    );
    assert_eq!(
        ran_on(&req(None, Some("big"), Some("other/solo")), &[]),
        "acme/big"
    );
    let s = pick(
        &req(None, Some("other/solo"), Some("acme/mid")),
        &two_jobs(),
    );
    assert_eq!(s.model.as_deref(), Some("acme/mid"));
    assert!(s.note.unwrap().contains("other/solo"));
}

/// An agent's own agents use the main chat's model, not the model of the agent above.
#[test]
fn every_level_uses_the_main_chats_model() {
    let mut request = req(None, None, Some("acme/big"));
    request.tier_base = Some("acme/mid".into());
    assert_eq!(ran_on(&request, &two_jobs()), "acme/mid");
    request.ask = Some("build".into());
    assert_eq!(ran_on(&request, &two_jobs()), "acme/mid");
    request.ask = Some("hard".into());
    assert_eq!(ran_on(&request, &two_jobs()), "acme/big");
}

// --- effort ---------------------------------------------------------------------------

fn with_effort(ask: Option<&str>, effort: &str) -> ModelRequest {
    ModelRequest {
        effort: Some(effort.into()),
        ..req(ask, None, None)
    }
}

#[test]
fn the_explicit_effort_overrides_the_scoped_effort() {
    let scoped = scope(&[entry("acme/big", None, Some("big"), Some("low"))]);
    let s = select_model(&with_effort(Some("big"), "high"), &available(), &scoped);
    let big = &available()[2];
    assert_eq!(s.effort, Some(clamp_effort(ThinkingLevel::High, big)));
}

#[test]
fn the_scoped_effort_is_used_when_no_effort_is_asked() {
    let scoped = scope(&[entry("acme/big", None, Some("big"), Some("low"))]);
    let s = pick(&req(Some("big"), None, None), &scoped);
    let big = &available()[2];
    assert_eq!(s.effort, Some(clamp_effort(ThinkingLevel::Low, big)));
}

#[test]
fn an_effort_the_model_does_not_support_is_clamped() {
    let scoped = scope(&[entry("acme/tiny", None, Some("tiny"), Some("xhigh"))]);
    let s = pick(&req(Some("tiny"), None, None), &scoped);
    let tiny = &available()[0];
    assert_eq!(s.effort, Some(clamp_effort(ThinkingLevel::XHigh, tiny)));
}

#[test]
fn no_effort_when_nothing_sets_one() {
    let s = pick(&req(None, None, Some("acme/mid")), &[]);
    assert_eq!(s.effort, None);
}

// --- the `--models` override (process-wide) ---------------------------------------

/// The override is one process-wide slot. The test holds the shared SERIAL lock
/// (the tool tests take it too) and always resets the slot, even on failure.
#[test]
fn the_models_override_replaces_the_scope_and_is_reset_after_use() {
    let _serial = crate::SERIAL.blocking_lock();
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_scoped_models_override(None);
        }
    }
    let _reset = Reset;
    assert!(!scoped_models_override_active());
    assert_eq!(scoped_models_override_flag(), None);

    let mid_high = entry("acme/mid", None, None, Some("high"));
    set_scoped_models_override(Some(vec![mid_high, entry("other/solo", None, None, None)]));
    assert!(scoped_models_override_active());
    // The flag form round-trips: `id:effort`, comma separated, no categories.
    assert_eq!(
        scoped_models_override_flag().as_deref(),
        Some("acme/mid:high,other/solo")
    );
    // The override is the scope, whatever the settings say; the cwd is never read.
    let scope = current_scope(std::path::Path::new("/nonexistent-cwd"), &available());
    let ids: Vec<String> = scope
        .iter()
        .map(|s| format!("{}/{}", s.model.provider, s.model.id))
        .collect();
    assert_eq!(ids, vec!["acme/mid".to_string(), "other/solo".to_string()]);
    assert_eq!(scope[0].effort, Some(ThinkingLevel::High));

    set_scoped_models_override(None);
    assert!(!scoped_models_override_active());
    assert_eq!(scoped_models_override_flag(), None);
}

#[test]
fn an_empty_models_override_has_no_flag_value() {
    let _serial = crate::SERIAL.blocking_lock();
    set_scoped_models_override(Some(Vec::new()));
    assert!(scoped_models_override_active());
    assert_eq!(scoped_models_override_flag(), None);
    set_scoped_models_override(None);
}
