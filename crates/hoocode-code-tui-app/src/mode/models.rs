//! Models and providers: `/model`, `/scoped-models`, cycling, and the Anthropic subscription notice.

use std::collections::HashSet;

use hoocode_ai_types::{Model, ThinkingLevel, Transport};
use hoocode_code_auth::AuthReadiness;
use hoocode_code_models::{find_exact_model_reference_match, resolve_scoped_models};
use hoocode_code_settings::{ImageUse, ScopedModel, SettingsManager, VideoUse};
use hoocode_code_tui_selectors::model_selector::{ModelSelectorComponent, ModelSelectorEvent};
use hoocode_code_tui_selectors::scoped_models_selector::{
    ScopedModelsEvent, ScopedModelsSelectorComponent,
};

use super::*;

/// Why a save is refused while `--models` sets the scope: that run's scope is the flag, and
/// writing it would put the flag list on disk.
pub(super) const MODELS_FLAG_NO_SAVE: &str =
    "--models is set for this run, so the scope cannot be saved. Start without --models to save.";

/// A transport's settings.json name.
pub(super) fn transport_name(transport: Transport) -> String {
    serde_json::to_value(transport)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "auto".into())
}

/// The saved `scopedModels` as concrete `provider/id` entries in list order,
/// one per model (a glob entry expands to its matches). Each entry's effort,
/// category, alias and image tag carry over; the alias goes to the first model
/// it names. A model named twice keeps one row, and the later entry fills in
/// what the first left unset (alias, category, effort), so nothing it carried
/// is lost. An `only` entry keeps its row (a tag, not chat scope): its tag is
/// `Only` unless a chat entry for the same model makes it `Also`.
fn concrete_scoped_entries(entries: &[ScopedModel], available: &[Model]) -> Vec<ScopedModel> {
    let mut concrete: Vec<ScopedModel> = Vec::new();
    for entry in entries {
        let mut alias = entry.alias.clone();
        // An `only` entry is no chat scope, so it is named as a plain entry here.
        let plain = ScopedModel {
            image: None,
            video: None,
            ..entry.clone()
        };
        for resolved in resolve_scoped_models(std::slice::from_ref(&plain), available) {
            let model = format!("{}/{}", resolved.model.provider, resolved.model.id);
            let effort = resolved.effort.map(|level| level.as_str().to_string());
            let alias_here = alias.take();
            match concrete.iter_mut().find(|c| c.model == model) {
                Some(existing) => {
                    existing.effort = existing.effort.take().or(effort);
                    existing.category = existing.category.or(resolved.category);
                    existing.alias = existing.alias.take().or(alias_here);
                    existing.image = merged_image(existing.image, entry.image);
                    existing.video = existing.video.or(entry.video);
                }
                None => concrete.push(ScopedModel {
                    model,
                    effort,
                    category: resolved.category,
                    alias: alias_here,
                    image: entry.image,
                    video: entry.video,
                }),
            }
        }
    }
    concrete
}

/// The image tag of a row that two entries share. Chat scope wins: a row
/// with a chat entry is `Also` when tagged; a row with only `only` entries is `Only`.
fn merged_image(first: Option<ImageUse>, second: Option<ImageUse>) -> Option<ImageUse> {
    if first.is_none() && second.is_none() {
        return None;
    }
    let chat = first != Some(ImageUse::Only) || second != Some(ImageUse::Only);
    Some(if chat { ImageUse::Also } else { ImageUse::Only })
}

/// The saved entries the picker cannot show because their models are not
/// available now (e.g. logged out). A save keeps them verbatim, so saving never
/// drops a scope entry the picker could not display.
fn unavailable_entries(saved: &[ScopedModel], available: &[Model]) -> Vec<ScopedModel> {
    saved
        .iter()
        .filter(|entry| {
            // An `only` entry of a model that is available is the picker's to save.
            let plain = ScopedModel {
                image: None,
                video: None,
                ..(*entry).clone()
            };
            resolve_scoped_models(std::slice::from_ref(&plain), available).is_empty()
        })
        .cloned()
        .collect()
}

/// What a picker save writes: the picked entries in priority order, then the
/// unavailable saved entries in their saved order. The picker holds one image
/// and one video tag, so a tag it picked clears the tag of an unavailable entry: a
/// media-only entry is dropped (it would turn chat on otherwise), an image `also`
/// one stays a chat entry.
fn entries_to_save(
    picked: Vec<ScopedModel>,
    saved: &[ScopedModel],
    available: &[Model],
) -> Vec<ScopedModel> {
    let image = picked.iter().any(|e| e.image.is_some());
    let video = picked.iter().any(|e| e.video.is_some());
    let mut all = picked;
    for entry in unavailable_entries(saved, available) {
        if entry.video.is_some() {
            if !video {
                all.push(entry);
            }
        } else if !image {
            all.push(entry);
        } else if entry.image != Some(ImageUse::Only) {
            all.push(ScopedModel {
                image: None,
                ..entry
            });
        }
    }
    all
}

/// The saved list with `model_ref` as the one video model: a `video: only` entry, in place of
/// any other video entry and of a chat entry for the same model (it does not chat).
fn with_video_model(saved: &[ScopedModel], model_ref: &str) -> Vec<ScopedModel> {
    let mut out: Vec<ScopedModel> = saved
        .iter()
        .filter(|e| e.video.is_none() && e.model != model_ref)
        .cloned()
        .collect();
    out.push(ScopedModel {
        model: model_ref.to_string(),
        effort: None,
        category: None,
        alias: None,
        image: None,
        video: Some(VideoUse::Only),
    });
    out
}

/// The saved list with `model_ref` (`provider/id`) as the one image model. The
/// model keeps its chat scope: `Also` when a chat entry names it, else `Only`
/// (an `only` entry, so a list of all models stays all models). The tag moves
/// off any other entry, and an `only` entry for another model goes.
fn with_image_model(
    saved: &[ScopedModel],
    model_ref: &str,
    available: &[Model],
) -> Vec<ScopedModel> {
    let chat_entries: Vec<ScopedModel> = saved
        .iter()
        .filter(|e| e.image != Some(ImageUse::Only))
        .cloned()
        .collect();
    let chat_now = resolve_scoped_models(&chat_entries, available)
        .iter()
        .any(|r| format!("{}/{}", r.model.provider, r.model.id) == model_ref);
    let mut found = false;
    let mut out: Vec<ScopedModel> = Vec::new();
    for entry in saved {
        if entry.model == model_ref && !found {
            found = true;
            let image = if entry.image == Some(ImageUse::Only) {
                ImageUse::Only
            } else {
                ImageUse::Also
            };
            out.push(ScopedModel {
                image: Some(image),
                ..entry.clone()
            });
        } else if entry.image != Some(ImageUse::Only) {
            out.push(ScopedModel {
                image: None,
                ..entry.clone()
            });
        }
    }
    if !found {
        let image = if chat_now {
            ImageUse::Also
        } else {
            ImageUse::Only
        };
        out.push(ScopedModel {
            model: model_ref.to_string(),
            effort: None,
            category: None,
            alias: None,
            image: Some(image),
            video: None,
        });
    }
    out
}

/// The providers among `models` whose stored OAuth token has expired, each
/// once, in model order. `readiness` must not do network I/O (the menu is
/// drawn on the UI thread).
fn expired_providers(models: &[Model], readiness: impl Fn(&str) -> AuthReadiness) -> Vec<String> {
    let mut seen = HashSet::new();
    models
        .iter()
        .filter(|m| seen.insert(m.provider.as_str()))
        .filter(|m| readiness(&m.provider) == AuthReadiness::NeedsRefresh)
        .map(|m| m.provider.clone())
        .collect()
}

/// The once-per-session latch behind the Anthropic subscription-auth
/// warning: true when the notice should show now. `uses_subscription_auth`
/// is asked only while the latch is open, and a `false` leaves it open.
///
/// Kept for the latch's unit tests; the warning itself now lives in the
/// status line's left slot (`StatusLineData::extra_usage`), which follows
/// the trigger continuously instead of firing once.
pub fn claim_anthropic_subscription_warning(
    shown: &mut bool,
    uses_subscription_auth: impl FnOnce() -> bool,
) -> bool {
    if *shown || !uses_subscription_auth() {
        return false;
    }
    *shown = true;
    true
}

impl Mode {
    /// `getModelCandidates`: the model scope when set, else every model with
    /// configured auth.
    fn model_candidates(&self) -> Vec<Model> {
        let scoped = self.session.scoped_models();
        if scoped.is_empty() {
            self.session.get_available_models()
        } else {
            scoped.into_iter().map(|s| s.model).collect()
        }
    }

    /// `updateAvailableProviderCount`: the footer names the provider once
    /// there is more than one.
    pub(super) fn update_available_provider_count(&mut self) {
        let providers: HashSet<String> = self
            .model_candidates()
            .into_iter()
            .map(|m| m.provider)
            .collect();
        self.footer_data
            .set_available_provider_count(providers.len());
        self.dirty.set(true);
    }

    /// `cycleModel`.
    pub(super) fn cycle_model(&mut self, forward: bool) {
        let direction = if forward {
            hoocode_code_agent_session::CycleDirection::Forward
        } else {
            hoocode_code_agent_session::CycleDirection::Backward
        };
        match self.session.cycle_model(direction) {
            None => {
                let message = if self.session.scoped_models().is_empty() {
                    "Only one model available"
                } else {
                    "Only one model in scope"
                };
                self.show_status(message);
            }
            Some(result) => {
                self.dirty.set(true);
                let thinking =
                    if result.model.reasoning && result.thinking_level != ThinkingLevel::Off {
                        format!(" (thinking: {})", result.thinking_level.as_str())
                    } else {
                        String::new()
                    };
                let name = if result.model.name.is_empty() {
                    &result.model.id
                } else {
                    &result.model.name
                };
                self.show_dial_step(
                    if forward {
                        "app.model.cycleBackward"
                    } else {
                        "app.model.cycleForward"
                    },
                    &format!("Switched to {name}{thinking}"),
                );
            }
        }
    }

    /// `handleModel`: `/model` opens the picker; `/model <ref>` switches on
    /// an exact match, else opens the picker searching for it.
    pub(super) fn handle_model_command(&mut self, search: Option<String>) {
        let Some(search) = search else {
            self.show_model_selector(None);
            return;
        };
        let candidates = self.model_candidates();
        let Some(model) = find_exact_model_reference_match(&search, &candidates).cloned() else {
            self.show_model_selector(Some(&search));
            return;
        };
        self.switch_model(model);
    }

    /// `session.setModel` and what the chrome shows about it.
    fn switch_model(&mut self, model: Model) {
        match self.session.set_model(model.clone()) {
            Ok(()) => {
                // The HUD shows the model: the frame must follow it.
                self.dirty.set(true);
                self.show_status(&format!("Model: {}", model.id));
            }
            Err(error) => self.show_error(&error.to_string()),
        }
    }

    /// `showModelSelector`.
    pub(super) fn show_model_selector(&mut self, initial_search: Option<&str>) {
        let load_error = self.session.model_registry().error().map(String::from);
        let available = self.session.get_available_models();
        // N14 (decision 3): the marker only. Reads the cached token state, no refresh.
        let expired = expired_providers(&available, |p| self.auth_storage.readiness(p, false));
        let mut selector = ModelSelectorComponent::new(
            self.session.model(),
            Ok(available),
            load_error,
            self.session
                .scoped_models()
                .into_iter()
                .map(|s| s.model)
                .collect(),
            initial_search,
        );
        selector.set_expired_providers(expired);
        let selector = handle(selector);
        self.set_picker(
            ActivePicker::Model(selector.clone()),
            as_component(&selector),
        );
    }

    /// `showModelsSelector`: the scoped models model cycling steps through,
    /// with their effort and category, loaded from `scopedModels`.
    pub(super) fn show_models_selector(&mut self) {
        // The picker reads what is on disk now, as the Image tool does.
        self.session.settings().reload();
        let all = self.session.get_available_models_with_media();
        if all.is_empty() {
            self.show_status("No models available");
            return;
        }
        let saved = self.session.settings().scoped_models();
        let scoped = saved.map(|entries| concrete_scoped_entries(&entries, &all));
        let selector = handle(ScopedModelsSelectorComponent::new(all, scoped));
        self.set_picker(
            ActivePicker::ScopedModels(selector.clone()),
            as_component(&selector),
        );
    }

    /// The picker's save (`Persist`): writes `scopedModels` (the project's when
    /// the project defines the key, else global) and applies the saved scope
    /// to the session. Refused while `--models` is set: that run's scope is the
    /// flag, and writing it would put the flag list on disk.
    fn persist_scoped_models(&mut self, picked: Vec<ScopedModel>) {
        self.session.settings().reload();
        if hoocode_code_subagents::instance::scoped_models_override_active() {
            self.show_error(MODELS_FLAG_NO_SAVE);
            return;
        }
        // An image-only model is a saved tag, so it counts as available here; it
        // is never in the chat scope.
        let with_images = self.session.get_available_models_with_media();
        let available = self.session.get_available_models();
        let saved = self.session.settings().scoped_models().unwrap_or_default();
        let entries = entries_to_save(picked, &saved, &with_images);
        if let Err(error) = SettingsManager::validate_scoped_models(&entries) {
            self.show_error(&format!("Model selection not saved: {error}"));
            return;
        }
        self.session.settings().set_scoped_models(&entries);
        // Resolved entries keep each model's effort and category, so alt+m
        // cycling applies them now.
        self.session
            .set_resolved_scoped_models(resolve_scoped_models(&entries, &available));
        self.update_available_provider_count();
        self.show_status("Model selection saved to settings");
    }

    /// Makes `model` the image model, or the video model when it is one (`scopedModels`,
    /// project or global as the chat scope is saved), and applies the saved scope to the
    /// session.
    pub(super) fn tag_media_model(&mut self, model: &Model) -> Result<(), String> {
        self.session.settings().reload();
        if hoocode_code_subagents::instance::scoped_models_override_active() {
            return Err(MODELS_FLAG_NO_SAVE.into());
        }
        // The chat models: a media-only model is never in the chat scope.
        let available = self.session.get_available_models();
        let saved = self.session.settings().scoped_models().unwrap_or_default();
        let model_ref = format!("{}/{}", model.provider, model.id);
        let entries = if model.is_video_only() {
            with_video_model(&saved, &model_ref)
        } else {
            with_image_model(&saved, &model_ref, &available)
        };
        SettingsManager::validate_scoped_models(&entries)?;
        self.session.settings().set_scoped_models(&entries);
        self.session
            .set_resolved_scoped_models(resolve_scoped_models(&entries, &available));
        self.update_available_provider_count();
        Ok(())
    }

    /// The model pickers' answers.
    pub(super) fn poll_model_selectors(&mut self) {
        match &self.picker {
            Some(ActivePicker::Model(selector)) => {
                let event = selector.borrow_mut().take_events().into_iter().next();
                if let Some(event) = event {
                    self.picker = None;
                    self.restore_editor();
                    if let ModelSelectorEvent::Select(model) = event {
                        self.switch_model(*model);
                    }
                }
            }
            Some(ActivePicker::ScopedModels(selector)) => {
                let events = selector.borrow_mut().take_events();
                for event in events {
                    match event {
                        // A change is only the picker's own state. The session scope
                        // moves on a save, never on a change, so Cancel leaves it as it was.
                        ScopedModelsEvent::Change(_) => {}
                        ScopedModelsEvent::Persist(entries) => self.persist_scoped_models(entries),
                        ScopedModelsEvent::Cancel => {
                            self.picker = None;
                            self.restore_editor();
                            return;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod scoped_save_tests {
    use super::*;
    use hoocode_code_settings::ModelCategoryName;

    fn model(provider: &str, id: &str) -> Model {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "api": "openai-completions", "provider": provider,
            "baseUrl": "http://x", "contextWindow": 1000, "maxTokens": 100,
        }))
        .unwrap()
    }

    fn entry(model: &str) -> ScopedModel {
        ScopedModel {
            model: model.into(),
            effort: None,
            category: None,
            alias: None,
            image: None,
            video: None,
        }
    }

    fn available() -> Vec<Model> {
        vec![model("acme", "mid"), model("acme", "big")]
    }

    #[test]
    fn a_save_keeps_saved_entries_for_models_that_are_not_available() {
        // `other/gone` is logged out: the picker cannot show it, but saving must
        // not drop it. It goes after the picked entries, in its saved order.
        let saved = vec![entry("other/gone"), entry("acme/mid"), entry("gone/also")];
        let picked = vec![entry("acme/big")];
        let saved_list = entries_to_save(picked, &saved, &available());
        let models: Vec<&str> = saved_list.iter().map(|e| e.model.as_str()).collect();
        assert_eq!(models, vec!["acme/big", "other/gone", "gone/also"]);
    }

    #[test]
    fn a_model_the_user_turned_off_is_not_kept_back() {
        // `acme/mid` is available and was switched off in the picker: it is gone.
        let saved = vec![entry("acme/mid")];
        let saved_list = entries_to_save(vec![entry("acme/big")], &saved, &available());
        assert_eq!(saved_list, vec![entry("acme/big")]);
    }

    #[test]
    fn a_duplicate_model_keeps_its_alias_category_and_effort() {
        // The same model listed twice: the first row keeps what it has, and the
        // second fills in the alias, category and effort the first left unset.
        let list = vec![
            ScopedModel {
                effort: Some("high".into()),
                ..entry("acme/mid")
            },
            ScopedModel {
                model: "acme/mid".into(),
                effort: Some("low".into()),
                category: Some(ModelCategoryName::Fast),
                alias: Some("mid".into()),
                image: None,
                video: None,
            },
        ];
        let concrete = concrete_scoped_entries(&list, &available());
        assert_eq!(concrete.len(), 1);
        assert_eq!(concrete[0].effort.as_deref(), Some("high"));
        assert_eq!(concrete[0].category, Some(ModelCategoryName::Fast));
        assert_eq!(concrete[0].alias.as_deref(), Some("mid"));
    }

    fn tagged(model: &str, image: ImageUse) -> ScopedModel {
        ScopedModel {
            image: Some(image),
            video: None,
            ..entry(model)
        }
    }

    #[test]
    fn an_only_entry_is_a_row_that_is_off_for_chat() {
        let concrete = concrete_scoped_entries(&[tagged("acme/big", ImageUse::Only)], &available());
        assert_eq!(concrete, vec![tagged("acme/big", ImageUse::Only)]);
    }

    #[test]
    fn a_chat_entry_and_an_only_tag_on_one_model_make_one_row_also() {
        let either_order = [
            vec![entry("acme/mid"), tagged("acme/mid", ImageUse::Only)],
            vec![tagged("acme/mid", ImageUse::Only), entry("acme/mid")],
        ];
        for list in either_order {
            let concrete = concrete_scoped_entries(&list, &available());
            assert_eq!(concrete, vec![tagged("acme/mid", ImageUse::Also)]);
        }
    }

    #[test]
    fn two_only_tags_on_one_model_stay_one_off_row() {
        let list = vec![
            tagged("acme/mid", ImageUse::Only),
            tagged("acme/mid", ImageUse::Only),
        ];
        assert_eq!(
            concrete_scoped_entries(&list, &available()),
            vec![tagged("acme/mid", ImageUse::Only)]
        );
    }

    #[test]
    fn tagging_with_no_saved_list_is_one_only_entry_so_all_models_stay() {
        let out = with_image_model(&[], "acme/big", &available());
        assert_eq!(out, vec![tagged("acme/big", ImageUse::Only)]);
    }

    #[test]
    fn tagging_a_model_in_the_chat_list_keeps_it_also() {
        let out = with_image_model(&[entry("acme/mid")], "acme/mid", &available());
        assert_eq!(out, vec![tagged("acme/mid", ImageUse::Also)]);
    }

    #[test]
    fn tagging_a_model_outside_the_chat_list_adds_only_and_keeps_the_list() {
        let out = with_image_model(&[entry("acme/mid")], "acme/big", &available());
        assert_eq!(
            out,
            vec![entry("acme/mid"), tagged("acme/big", ImageUse::Only)]
        );
        assert!(SettingsManager::validate_scoped_models(&out).is_ok());
    }

    #[test]
    fn tagging_moves_the_tag_off_the_old_model() {
        let saved = vec![tagged("acme/mid", ImageUse::Also), entry("acme/big")];
        let out = with_image_model(&saved, "acme/big", &available());
        assert_eq!(
            out,
            vec![entry("acme/mid"), tagged("acme/big", ImageUse::Also)]
        );
    }

    #[test]
    fn tagging_an_only_model_again_keeps_it_off_for_chat() {
        let saved = vec![entry("acme/mid"), tagged("acme/big", ImageUse::Only)];
        let out = with_image_model(&saved, "acme/big", &available());
        assert_eq!(out, saved);
    }

    #[test]
    fn moving_the_tag_off_an_only_entry_drops_that_entry() {
        let saved = vec![tagged("acme/big", ImageUse::Only)];
        let out = with_image_model(&saved, "acme/mid", &available());
        assert_eq!(out, vec![tagged("acme/mid", ImageUse::Only)]);
    }

    #[test]
    fn a_save_with_a_tag_drops_an_unavailable_only_entry_and_keeps_an_also_one() {
        let saved = vec![
            tagged("gone/x", ImageUse::Only),
            tagged("gone/also", ImageUse::Also),
        ];
        let out = entries_to_save(
            vec![tagged("acme/big", ImageUse::Only)],
            &saved,
            &available(),
        );
        assert_eq!(
            out,
            vec![tagged("acme/big", ImageUse::Only), entry("gone/also")]
        );
    }

    #[test]
    fn a_save_without_a_tag_keeps_an_unavailable_only_entry() {
        let saved = vec![tagged("gone/x", ImageUse::Only)];
        let out = entries_to_save(vec![entry("acme/mid")], &saved, &available());
        assert_eq!(
            out,
            vec![entry("acme/mid"), tagged("gone/x", ImageUse::Only)]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_code_settings::ModelCategoryName;
    use serde_json::json;

    fn model(provider: &str, id: &str) -> Model {
        serde_json::from_value(json!({
            "id": id, "name": id, "api": "anthropic-messages", "provider": provider,
            "baseUrl": "https://example.test", "reasoning": true, "input": ["text"],
            "cost": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 128000, "maxTokens": 8192,
        }))
        .unwrap()
    }

    #[test]
    fn expired_marker_goes_to_providers_that_need_a_refresh() {
        let models = vec![
            model("stale", "s-1"),
            model("stale", "s-2"),
            model("fresh", "f-1"),
            model("none", "n-1"),
        ];
        let expired = expired_providers(&models, |p| match p {
            "stale" => AuthReadiness::NeedsRefresh,
            "none" => AuthReadiness::Missing,
            _ => AuthReadiness::Ready,
        });
        assert_eq!(expired, vec!["stale".to_string()]);
    }

    /// The picker opens on the saved list with each concrete model's effort,
    /// category and alias: a glob expands to its matches, which share the
    /// entry's effort and category, and the alias goes to the first match only.
    #[test]
    fn picker_entries_expand_globs_and_keep_effort_category_and_alias() {
        let available = vec![
            model("acme", "quick-a"),
            model("acme", "quick-b"),
            model("acme", "big"),
        ];
        let saved = vec![
            ScopedModel {
                model: "acme/quick-*".into(),
                effort: Some("low".into()),
                category: Some(ModelCategoryName::Fast),
                alias: Some("quick".into()),
                image: None,
                video: None,
            },
            ScopedModel {
                model: "acme/big".into(),
                effort: Some("high".into()),
                category: Some(ModelCategoryName::Capable),
                alias: None,
                image: None,
                video: None,
            },
        ];

        let concrete = concrete_scoped_entries(&saved, &available);

        let ids: Vec<&str> = concrete.iter().map(|e| e.model.as_str()).collect();
        assert_eq!(ids, ["acme/quick-a", "acme/quick-b", "acme/big"]);
        for quick in &concrete[..2] {
            assert_eq!(quick.effort.as_deref(), Some("low"));
            assert_eq!(quick.category, Some(ModelCategoryName::Fast));
        }
        assert_eq!(concrete[0].alias.as_deref(), Some("quick"));
        assert_eq!(concrete[1].alias, None);
        assert_eq!(concrete[2].effort.as_deref(), Some("high"));
        assert_eq!(concrete[2].category, Some(ModelCategoryName::Capable));
    }
}
