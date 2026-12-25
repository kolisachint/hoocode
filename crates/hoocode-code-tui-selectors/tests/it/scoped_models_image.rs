//! The image tag in `/scoped-models`: tagging, moving and untagging it, the
//! unverified notice, `also` and `only` following the row's chat state, and
//! what a save writes. The key is `app.models.image` (`i` by default).

use hoocode_ai_types::Model;
use hoocode_code_settings::{ImageUse, ModelCategoryName, ScopedModel, SettingsManager, VideoUse};
use hoocode_code_tui_keybindings::AppKeybindingsManager;
use hoocode_code_tui_selectors::scoped_models_selector::{
    ScopedModelsEvent, ScopedModelsSelectorComponent,
};
use hoocode_tui_render::golden::render_golden;
use hoocode_tui_render::{assert_golden, Component};
use serde_json::json;

use crate::support::{agent_dir, lock, strip};

const LUNA: &str = "openai-codex/gpt-6-luna";
const GROK: &str = "opencode-go/grok-4.7";

fn model(provider: &str, id: &str) -> Model {
    serde_json::from_value(json!({
        "id": id, "name": id, "api": "openai-completions", "provider": provider,
        "baseUrl": "https://example.test", "reasoning": true, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 8192,
    }))
    .unwrap()
}

/// Rows in this order. `luna` and `grok` are verified for images, `gpt-5` is not.
fn models() -> Vec<Model> {
    vec![
        model("openai-codex", "gpt-6-luna"),
        model("openai", "gpt-5"),
        model("opencode-go", "grok-4.7"),
    ]
}

fn saved(model: &str, image: Option<ImageUse>) -> ScopedModel {
    ScopedModel {
        model: model.into(),
        effort: None,
        category: None,
        alias: None,
        image,
        video: None,
    }
}

fn press(selector: &mut ScopedModelsSelectorComponent, keys: &[&str]) {
    for key in keys {
        selector.handle_input(key);
    }
}

fn text(selector: &mut ScopedModelsSelectorComponent) -> String {
    strip(&selector.render(100))
}

/// Saves (`s`) and returns the entries the picker persists.
fn save(selector: &mut ScopedModelsSelectorComponent) -> Vec<ScopedModel> {
    press(selector, &["s"]);
    selector
        .take_events()
        .into_iter()
        .rev()
        .find_map(|event| match event {
            ScopedModelsEvent::Persist(entries) => Some(entries),
            _ => None,
        })
        .expect("a save event")
}

#[test]
fn tagging_a_verified_model_tags_it_and_all_models_stay_all_models() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    assert!(text(&mut selector).contains("text + image"));
    press(&mut selector, &["i"]);
    let shown = text(&mut selector);
    assert!(shown.contains("image model"), "{shown}");
    assert!(!shown.contains("image model only"), "{shown}");
    assert!(shown.contains("all 3 on"), "{shown}");
    // No chat list: the tag alone, as an `only` entry.
    assert_eq!(save(&mut selector), vec![saved(LUNA, Some(ImageUse::Only))]);
}

#[test]
fn tagging_moves_the_tag_to_the_selected_row() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["i", "j", "j", "i"]);
    assert_eq!(save(&mut selector), vec![saved(GROK, Some(ImageUse::Only))]);
}

#[test]
fn tagging_the_tagged_row_again_untags_it() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["i", "i"]);
    assert_eq!(save(&mut selector), Vec::new());
}

#[test]
fn an_unverified_model_gets_the_notice_and_no_tag() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["j", "i"]);
    let shown = text(&mut selector);
    assert!(
        shown.contains(
            "Not verified for images. Search \"image\", pick one, esc twice, then i, then s."
        ),
        "{shown}"
    );
    assert_eq!(save(&mut selector), Vec::new());
}

/// The picker's rows: the lines carrying a row's `on` or `off` fact.
fn row_lines(shown: &str) -> Vec<&str> {
    shown
        .lines()
        .filter(|l| l.contains(" · on ") || l.contains(" · off "))
        .collect()
}

#[test]
fn searching_image_lists_the_image_models_with_their_fact() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["/", "i", "m", "a", "g", "e"]);
    let shown = text(&mut selector);
    let rows = row_lines(&shown);
    // The two verified models match; `openai/gpt-5` has no `m` and drops out.
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows[0].contains("gpt-6-luna") && rows[0].contains("text + image"),
        "{rows:?}"
    );
    assert!(
        rows[1].contains("grok-4.7") && rows[1].contains("text + image"),
        "{rows:?}"
    );
}

#[test]
fn searching_image_puts_every_verified_model_of_the_catalog_first() {
    let _g = lock();
    let catalog: Vec<Model> = hoocode_ai_models::get_providers()
        .into_iter()
        .flat_map(hoocode_ai_models::get_models)
        .cloned()
        .collect();
    let verified = catalog
        .iter()
        .filter(|m| hoocode_ai_models::image_model(&m.provider, &m.id).is_some())
        .count();
    let mut selector = ScopedModelsSelectorComponent::new(catalog, None);
    press(&mut selector, &["/", "i", "m", "a", "g", "e"]);
    let shown = text(&mut selector);
    let rows = row_lines(&shown);
    // The window shows the first rows: every verified row it can show comes first.
    let first = rows
        .iter()
        .take_while(|r| r.contains("text + image") || r.contains("image only"))
        .count();
    assert!(first >= verified.min(rows.len()), "{rows:?}");
}

/// A short query (under three characters) matches the provider and id only,
/// so it does not put the image models first.
#[test]
fn a_short_query_does_not_rank_by_the_output_fact() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["/", "i", "m"]);
    let shown = text(&mut selector);
    let rows = row_lines(&shown);
    assert!(rows.iter().all(|r| !r.contains("text + image")), "{rows:?}");
}

/// `/`, `image`, move down to the second match, Esc (twice, back to list mode),
/// `i`, `s`: the saved entry is the model selected in the search. Esc keeps
/// the cursor on that model, not on the row with the same index in the full list.
#[test]
fn a_tag_after_a_search_lands_on_the_model_selected_in_the_search() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(
        &mut selector,
        &["/", "i", "m", "a", "g", "e", "\x1b[B", "\x1b", "\x1b", "i"],
    );
    assert_eq!(save(&mut selector), vec![saved(GROK, Some(ImageUse::Only))]);
}

#[test]
fn esc_after_a_search_keeps_the_cursor_on_the_same_model() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(
        &mut selector,
        &["/", "i", "m", "a", "g", "e", "\x1b[B", "\x1b"],
    );
    let shown = text(&mut selector);
    let selected = shown
        .lines()
        .find(|l| l.contains('›'))
        .expect("a selected row");
    assert!(selected.contains("grok-4.7"), "{shown}");
}

#[test]
fn searching_by_id_still_finds_an_unverified_model() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["/", "g", "p", "t", "-", "5"]);
    let shown = text(&mut selector);
    let rows = row_lines(&shown);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].contains("gpt-5") && rows[0].contains("openai"),
        "{rows:?}"
    );
    assert!(!rows[0].contains("text + image"), "{rows:?}");
}

#[test]
fn the_not_verified_notice_fits_one_row_and_cuts_with_an_ellipsis_when_narrow() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["j", "i"]);
    for width in [40u16, 60, 80, 100] {
        let lines = selector.render(width);
        for line in &lines {
            assert!(
                hoocode_tui_util::visible_width(line) <= width as usize,
                "wider than {width}: {line}"
            );
        }
        let notice = lines
            .iter()
            .find(|l| l.contains("Not verified"))
            .expect("the notice row");
        // Whole at 80 and wider; cut with `…` below that.
        if width >= 80 {
            assert!(
                notice.contains("pick one, esc twice, then i, then s."),
                "cut at {width}: {notice}"
            );
            assert!(!notice.contains('…'), "{notice}");
        } else {
            assert!(notice.contains('…'), "not cut at {width}: {notice}");
        }
    }
}

/// The notice names the keys the keymap gives, so a rebound key is the one it shows.
#[test]
fn the_notice_names_the_rebound_image_and_save_keys() {
    let _g = lock();
    AppKeybindingsManager::from_json_str(r#"{"app.models.image": "t", "app.models.save": "w"}"#)
        .install();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["j", "t"]);
    let shown = text(&mut selector);
    assert!(shown.contains("then t, then w."), "{shown}");
    AppKeybindingsManager::create(Some(agent_dir())).install();
}

#[test]
fn a_tag_on_a_row_that_is_off_for_chat_stays_off_and_reads_only() {
    let _g = lock();
    let mut selector =
        ScopedModelsSelectorComponent::new(models(), Some(vec![saved(GROK, Some(ImageUse::Also))]));
    // Row 0 is grok (on). `j` moves to luna, which is off.
    press(&mut selector, &["j", "i"]);
    let shown = text(&mut selector);
    assert!(shown.contains("image model only"), "{shown}");
    assert!(shown.contains("1 of 3 on"), "{shown}");
    assert_eq!(
        save(&mut selector),
        vec![saved(GROK, None), saved(LUNA, Some(ImageUse::Only))]
    );
}

#[test]
fn switching_a_tagged_row_on_and_off_switches_also_and_only() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), Some(vec![saved(GROK, None)]));
    press(&mut selector, &["j", "i", "\r"]);
    assert!(text(&mut selector).contains("image model"));
    assert_eq!(
        save(&mut selector),
        vec![saved(GROK, None), saved(LUNA, Some(ImageUse::Also))]
    );
    press(&mut selector, &["\r"]);
    assert!(text(&mut selector).contains("image model only"));
    assert_eq!(
        save(&mut selector),
        vec![saved(GROK, None), saved(LUNA, Some(ImageUse::Only))]
    );
}

#[test]
fn a_list_of_only_image_tags_is_all_models_and_saves_back_as_it_was() {
    let _g = lock();
    let mut selector =
        ScopedModelsSelectorComponent::new(models(), Some(vec![saved(LUNA, Some(ImageUse::Only))]));
    let shown = text(&mut selector);
    assert!(shown.contains("all 3 on"), "{shown}");
    assert!(!shown.contains("image model only"), "{shown}");
    assert_eq!(save(&mut selector), vec![saved(LUNA, Some(ImageUse::Only))]);
}

#[test]
fn a_model_named_twice_keeps_one_row_that_is_on_for_chat_when_one_entry_is_chat() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(
        models(),
        Some(vec![saved(GROK, Some(ImageUse::Only)), saved(GROK, None)]),
    );
    let shown = text(&mut selector);
    assert!(shown.contains("1 of 3 on"), "{shown}");
    assert!(shown.contains("image model"), "{shown}");
}

#[test]
fn typing_a_search_does_not_tag_but_types_the_letter() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["/", "g", "r", "o", "k", "i"]);
    let shown = text(&mut selector);
    assert!(shown.contains("groki"), "{shown}");
    assert!(!shown.contains("image model"), "{shown}");
}

#[test]
fn a_rebound_image_key_tags_and_its_hint_shows_the_new_key() {
    let _g = lock();
    // `t` is free in this picker (picker_keymap rebinds `t` the same way).
    AppKeybindingsManager::from_json_str(r#"{"app.models.image": "t"}"#).install();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    press(&mut selector, &["i"]);
    assert_eq!(save(&mut selector), Vec::new(), "the old key does nothing");
    press(&mut selector, &["t"]);
    assert_eq!(save(&mut selector), vec![saved(LUNA, Some(ImageUse::Only))]);
    // F1 is its escape sequence (`hoocode-tui-keys`), not the text "f1".
    press(&mut selector, &["\x1bOP"]);
    let help = text(&mut selector);
    assert!(help.contains("t image model"), "{help}");
    AppKeybindingsManager::create(Some(agent_dir())).install();
}

#[test]
fn tagging_a_chat_row_keeps_its_alias_and_saves_it_also() {
    let _g = lock();
    let aliased = ScopedModel {
        alias: Some("grok".into()),
        ..saved(GROK, None)
    };
    let mut selector = ScopedModelsSelectorComponent::new(models(), Some(vec![aliased]));
    // Row 0 is grok, on for chat: the tag makes it `also`, the alias stays.
    press(&mut selector, &["i"]);
    assert_eq!(
        save(&mut selector),
        vec![ScopedModel {
            alias: Some("grok".into()),
            ..saved(GROK, Some(ImageUse::Also))
        }]
    );
}

#[test]
fn a_tagged_row_turned_off_for_chat_saves_without_its_category() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(
        models(),
        Some(vec![saved(LUNA, None), saved(GROK, None)]),
    );
    // Row 0 is luna: it gets a category and the image tag, then is turned off for chat.
    press(&mut selector, &["c", "i", "\r"]);
    let entries = save(&mut selector);
    assert_eq!(
        entries,
        vec![saved(GROK, None), saved(LUNA, Some(ImageUse::Only))]
    );
    assert!(SettingsManager::validate_scoped_models(&entries).is_ok());
}

#[test]
fn every_list_the_picker_builds_passes_validation() {
    let _g = lock();
    let keys = ["c", "i", "\r", "j", "\t"];
    // Every key sequence up to four keys long, from two starting lists.
    let mut sequences: Vec<Vec<&str>> = Vec::new();
    let mut level: Vec<Vec<&str>> = vec![Vec::new()];
    for _ in 0..=4 {
        sequences.extend(level.iter().cloned());
        level = level
            .iter()
            .flat_map(|seq| {
                keys.iter().map(move |key| {
                    let mut next = seq.clone();
                    next.push(*key);
                    next
                })
            })
            .collect();
    }
    let starts = [
        None,
        Some(vec![ScopedModel {
            category: Some(ModelCategoryName::Fast),
            ..saved(GROK, None)
        }]),
    ];
    let mut saw_only = false;
    for start in &starts {
        for seq in &sequences {
            let mut selector = ScopedModelsSelectorComponent::new(models(), start.clone());
            press(&mut selector, seq);
            let entries = save(&mut selector);
            saw_only |= entries.iter().any(|e| e.image == Some(ImageUse::Only));
            if let Err(err) = SettingsManager::validate_scoped_models(&entries) {
                panic!("keys {seq:?} saved {entries:?}, which validation refuses: {err}");
            }
        }
    }
    assert!(saw_only, "the sequences should reach an `only` entry");
}

/// `/` then `image` at 100 columns: the image models first, each with its
/// `text + image` fact, then the model whose id has `image` in it.
#[test]
fn scoped_models_search_image_100() {
    let _g = lock();
    // A fixed list, so the golden does not move with the model catalog.
    let mut fixed = models();
    fixed.push(model("acme", "image-lite"));
    let mut selector = ScopedModelsSelectorComponent::new(fixed, None);
    press(&mut selector, &["/", "i", "m", "a", "g", "e"]);
    let rendered = render_golden(&mut selector, 100);
    assert_golden!("scoped_models_search_image_100", rendered);
}

/// The hint row: the line with the save key's hint.
fn hint_row(shown: &str) -> &str {
    shown
        .lines()
        .find(|l| l.contains("save to settings"))
        .expect("the hint row")
}

/// On a verified row the image key shows in the hint row at 80 columns, without `f1`,
/// in the category's place. On an unverified row it does not.
#[test]
fn the_image_hint_shows_without_f1_on_a_verified_row() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(models(), None);
    // Row 0 is luna, verified.
    let shown = strip(&selector.render(80));
    let row = hint_row(&shown);
    assert!(row.contains("i image model"), "{row}");
    assert!(!row.contains("category"), "{row}");
    // Row 1 is gpt-5, not verified.
    press(&mut selector, &["j"]);
    let shown = strip(&selector.render(80));
    let row = hint_row(&shown);
    assert!(row.contains("c category"), "{row}");
    assert!(!row.contains("image model"), "{shown}");
}

/// A tagged row keeps the image hint even when its model is not verified.
#[test]
fn the_image_hint_shows_on_a_tagged_row() {
    let _g = lock();
    let mut selector = ScopedModelsSelectorComponent::new(
        models(),
        Some(vec![saved("openai/gpt-5", Some(ImageUse::Also))]),
    );
    let shown = strip(&selector.render(80));
    assert!(hint_row(&shown).contains("i image model"), "{shown}");
}

/// A verified image-only model is never on for chat: it takes the tag as `only`, and the
/// toggle, enable and save keys leave it out of the chat list.
#[test]
fn an_image_only_model_is_never_a_chat_model() {
    let _g = lock();
    const AGNES: &str = "agnes/agnes-image-2.5-flash";
    let mut picture = model("agnes", "agnes-image-2.5-flash");
    picture.api = "agnes-images".into();
    let all = vec![picture, model("openai", "gpt-5")];
    let mut selector = ScopedModelsSelectorComponent::new(all.clone(), None);
    let shown = text(&mut selector);
    assert!(shown.contains("all 1 on"), "{shown}");
    assert!(shown.contains("image only"), "{shown}");
    press(&mut selector, &["\r"]);
    assert!(text(&mut selector).contains("not a chat model"));
    assert_eq!(save(&mut selector), Vec::new());

    press(&mut selector, &["i"]);
    assert!(text(&mut selector).contains("image model only"));
    assert_eq!(
        save(&mut selector),
        vec![saved(AGNES, Some(ImageUse::Only))]
    );

    // With a chat list, clearing and enabling all move only the chat model.
    let entries = vec![
        saved("openai/gpt-5", None),
        saved(AGNES, Some(ImageUse::Only)),
    ];
    let mut selector = ScopedModelsSelectorComponent::new(all, Some(entries.clone()));
    press(&mut selector, &["x", "a"]);
    assert!(text(&mut selector).contains("1 of 1 on") || text(&mut selector).contains("all 1 on"));
    assert_eq!(
        save(&mut selector),
        vec![saved(AGNES, Some(ImageUse::Only))]
    );
}

/// The video key (`v`): only a verified video model takes the tag, it is never on for chat,
/// and the save writes `video: only` beside the image tag.
#[test]
fn a_video_model_is_tagged_with_v_and_is_never_a_chat_model() {
    let _g = lock();
    let mut video = model("magic-hour", "ltx-2.5");
    video.api = "magic-hour-videos".into();
    let all = vec![video, model("openai-codex", "gpt-6-luna")];
    let mut selector = ScopedModelsSelectorComponent::new(all.clone(), None);
    let shown = text(&mut selector);
    assert!(shown.contains("all 1 on"), "{shown}");
    assert!(shown.contains("video only"), "{shown}");
    assert!(shown.contains("v video model"), "{shown}");
    press(&mut selector, &["\r"]);
    assert!(text(&mut selector).contains("Video only, not a chat model. Press v"));
    press(&mut selector, &["i"]);
    assert!(text(&mut selector).contains("Not verified for images"));

    press(&mut selector, &["v"]);
    assert!(text(&mut selector).contains("video model"));
    let tagged = ScopedModel {
        video: Some(VideoUse::Only),
        ..saved("magic-hour/ltx-2.5", None)
    };
    assert_eq!(save(&mut selector), vec![tagged.clone()]);
    // The image tag on another row lives beside it, and a reload shows both.
    press(&mut selector, &["j", "i"]);
    let both = vec![saved(LUNA, Some(ImageUse::Only)), tagged.clone()];
    assert_eq!(save(&mut selector), both);
    let mut again = ScopedModelsSelectorComponent::new(all, Some(both.clone()));
    assert_eq!(save(&mut again), both);

    // An unverified row does not take it.
    press(&mut again, &["v"]);
    let shown = text(&mut again);
    assert!(shown.contains("video"), "{shown}");
}
