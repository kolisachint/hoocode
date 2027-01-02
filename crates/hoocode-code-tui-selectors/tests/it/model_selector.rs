//! The model picker's own behaviour.

use hoocode_ai_types::Model;
use hoocode_code_tui_selectors::model_selector::{ModelSelectorComponent, ModelSelectorEvent};
use hoocode_code_tui_theme::SELECT_CURSOR;
use hoocode_tui_render::Component;
use serde_json::json;

use crate::support::{lock, strip};

fn model(provider: &str, id: &str, name: &str) -> Model {
    serde_json::from_value(json!({
        "id": id, "name": name, "api": "openai-completions", "provider": provider,
        "baseUrl": "https://example.test", "reasoning": true, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 8192,
    }))
    .unwrap()
}

fn faux() -> Vec<Model> {
    vec![
        model("faux", "faux-1", "One"),
        model("faux", "faux-2", "Two"),
        model("faux", "faux-3", "Three"),
    ]
}

/// The model id on each list row, in order (the row format: mark, id,
/// then the provider, then the secondary facts). `provider` picks the rows:
/// the detail column beside the list prints on the same lines, and its
/// `id  in use` line has no provider after the id. Price may drop on a
/// narrow row, so it is not the key.
fn listed_ids(rendered: &str, provider: &str) -> Vec<String> {
    rendered
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            // Thin (`│`) or console-thick (`┃`) frame edge.
            let trimmed = trimmed.strip_prefix(['│', '┃']).unwrap_or(trimmed);
            let trimmed = trimmed.strip_suffix(['│', '┃']).unwrap_or(trimmed).trim();
            let trimmed = trimmed.strip_prefix(SELECT_CURSOR).unwrap_or(trimmed);
            let mut cols = trimmed.split_whitespace();
            // Depth-2 rows carry their state as the mark (`●`/`○`).
            let mut id = cols.next()?;
            if id == "●" || id == "○" {
                id = cols.next()?;
            }
            // The detail column prints on the same lines as the first rows.
            if ["name", "provider", "context", "price", "thinking"].contains(&id) {
                return None;
            }
            let row_provider = cols.next()?;
            (row_provider == provider).then(|| id.to_string())
        })
        .collect()
}

/// The full text of the list row for one model id.
fn row_for<'a>(rendered: &'a str, id: &str) -> &'a str {
    rendered
        .lines()
        .find(|line| {
            let trimmed = line.trim();
            let trimmed = trimmed.strip_prefix(['│', '┃']).unwrap_or(trimmed);
            let trimmed = trimmed.strip_suffix(['│', '┃']).unwrap_or(trimmed).trim();
            let trimmed = trimmed.strip_prefix(SELECT_CURSOR).unwrap_or(trimmed);
            let mut cols = trimmed.split_whitespace();
            // Depth-2 rows carry their state as the mark (`●`/`○`).
            let mut first = cols.next();
            if first == Some("●") || first == Some("○") {
                first = cols.next();
            }
            first == Some(id)
        })
        .unwrap_or_else(|| panic!("no row for {id} in:\n{rendered}"))
}

#[test]
fn lists_the_current_model_first_ticked_then_by_provider() {
    let _g = lock();
    let models = vec![
        model("zeta", "z-1", "Z"),
        model("alpha", "a-1", "A"),
        model("mid", "m-1", "M"),
    ];
    let current = models[2].clone();
    let mut selector = ModelSelectorComponent::new(Some(current), Ok(models), None, None);
    let rendered = strip(&selector.render(100));
    let current_row = row_for(&rendered, "m-1");
    assert!(current_row.contains("in use"), "{rendered}");
    assert!(current_row.contains("m-1"), "{rendered}");
    let order: Vec<_> = rendered
        .lines()
        .filter_map(|l| ["z-1", "a-1", "m-1"].into_iter().find(|id| l.contains(id)))
        .collect();
    assert_eq!(order, ["m-1", "a-1", "z-1"]);
}

#[test]
fn marks_only_the_models_of_expired_providers() {
    let _g = lock();
    let models = vec![model("alpha", "a-1", "A"), model("beta", "b-1", "B")];
    let mut selector = ModelSelectorComponent::new(None, Ok(models), None, None);
    selector.set_expired_providers(["beta".to_string()]);
    let rendered = strip(&selector.render(100));
    let expired_row = row_for(&rendered, "b-1");
    assert!(expired_row.contains("expired"), "{rendered}");
    let fresh_row = row_for(&rendered, "a-1");
    assert!(!fresh_row.contains("expired"), "{rendered}");
    assert_eq!(rendered.matches("expired").count(), 1, "{rendered}");
}

#[test]
fn no_model_is_marked_expired_by_default() {
    let _g = lock();
    let models = vec![model("alpha", "a-1", "A")];
    let mut selector = ModelSelectorComponent::new(None, Ok(models), None, None);
    let rendered = strip(&selector.render(100));
    assert!(!rendered.contains("expired"), "{rendered}");
}

#[test]
fn typing_narrows_and_enter_selects_the_highlighted_model() {
    let _g = lock();
    let models = faux();
    let mut selector = ModelSelectorComponent::new(Some(models[0].clone()), Ok(models), None, None);
    selector.handle_input("2");
    let rendered = strip(&selector.render(100));
    assert_eq!(listed_ids(&rendered, "faux"), ["faux-2"]);
    selector.handle_input("\r");
    match selector.take_events().as_slice() {
        [ModelSelectorEvent::Select(m)] => assert_eq!(m.id, "faux-2"),
        other => panic!("unexpected {other:?}"),
    }
    selector.handle_input("\x1b");
    assert_eq!(selector.take_events(), vec![ModelSelectorEvent::Cancel]);
}

#[test]
fn home_and_end_stay_in_the_query_but_page_keys_move_the_list() {
    let _g = lock();
    let models = faux();
    let mut selector = ModelSelectorComponent::new(Some(models[0].clone()), Ok(models), None, None);
    // The query line keeps Home and End: the list cursor does not move.
    selector.handle_input("\x1b[F");
    selector.handle_input("\x1b[H");
    selector.handle_input("\r");
    match selector.take_events().as_slice() {
        [ModelSelectorEvent::Select(m)] => assert_eq!(m.id, "faux-1"),
        other => panic!("unexpected {other:?}"),
    }
    // PgDn jumps the list by a page, clamped to the last row.
    selector.handle_input("\x1b[6~");
    selector.handle_input("\r");
    match selector.take_events().as_slice() {
        [ModelSelectorEvent::Select(m)] => assert_eq!(m.id, "faux-3"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn up_and_down_clamp() {
    let _g = lock();
    let models = faux();
    let mut selector =
        ModelSelectorComponent::new(Some(models[0].clone()), Ok(models.clone()), None, None);
    let rendered = strip(&selector.render(100));
    assert_eq!(listed_ids(&rendered, "faux").len(), 3);
    // The current model (One) is first; up at the top stays put.
    selector.handle_input("\x1b[A");
    assert!(strip(&selector.render(100)).contains("One"));
    selector.handle_input("\x1b[B");
    assert!(strip(&selector.render(100)).contains("Two"));
}

#[test]
fn an_unlistable_registry_shows_its_error() {
    let _g = lock();
    let mut selector = ModelSelectorComponent::new(None, Err("boom\nsecond".into()), None, None);
    let rendered = strip(&selector.render(100));
    assert!(rendered.contains("boom"));
    assert!(rendered.contains("second"));
    assert!(!rendered.contains("No matching models"));
}
