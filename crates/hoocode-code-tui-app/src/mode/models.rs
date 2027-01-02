//! Models and providers: `/model` (one model for each kind of work), cycling, and the Anthropic subscription notice.

use std::collections::HashSet;

use hoocode_ai_types::{ThinkingLevel, Transport};
use hoocode_code_auth::AuthReadiness;
use hoocode_code_models::{find_exact_model_reference_match, resolve_scoped_models};
use hoocode_code_settings::{Job, ScopedModel, SettingsManager};
use hoocode_code_tui_selectors::model_selector::{
    ModelSelectorComponent, ModelSelectorEvent, PickFor,
};
use hoocode_code_tui_selectors::models_pane::{
    next_effort, ModelsPane, ModelsPaneEvent, RowModel, Work,
};

use super::model_list::{
    job_entry, reference, with_effort, with_job, with_main, with_picture, with_video, without_job,
    without_picture, without_video,
};
use super::settings::MediaTool;
use super::*;

/// Why a save is refused while `--models` sets the scope: that run's scope is the flag, and
/// writing it would put the flag list on disk.
pub(super) const MODELS_FLAG_NO_SAVE: &str =
    "--models is set for this run, so the choice cannot be saved. Start without --models to change it.";

/// A transport's settings.json name.
pub(super) fn transport_name(transport: Transport) -> String {
    serde_json::to_value(transport)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "auto".into())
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

    /// `/model` opens the Models pane; `/model <ref>` switches the main chat on
    /// an exact match, else opens its picker searching for it.
    pub(super) fn handle_model_command(&mut self, search: Option<String>) {
        let Some(search) = search else {
            self.show_models_pane(Work::Main);
            return;
        };
        let available = self.session.get_available_models();
        let Some(model) = find_exact_model_reference_match(&search, &available).cloned() else {
            self.show_model_selector(Some(&search));
            return;
        };
        self.switch_model(model);
    }

    /// `session.setModel` and what the chrome shows about it. The saved list
    /// follows, so the next session starts on this model too.
    fn switch_model(&mut self, model: Model) {
        let old = self.session.model().map(|m| reference(&m));
        match self.session.set_model(model.clone()) {
            Ok(()) => {
                // The HUD shows the model: the frame must follow it.
                self.dirty.set(true);
                self.show_status(&format!("Model: {}", model.id));
                if scope_from_flag() {
                    return;
                }
                let saved = self.saved_models();
                let available = self.session.get_available_models();
                let listed =
                    with_main(&saved, old.as_deref(), Some(&reference(&model)), &available);
                if listed != saved {
                    if let Err(error) = self.save_models(&listed) {
                        self.show_error(&error);
                    }
                }
            }
            Err(error) => self.show_error(&error.to_string()),
        }
    }

    /// The main chat's picker on its own: the model key, and `/model <text>`.
    pub(super) fn show_model_selector(&mut self, initial_search: Option<&str>) {
        let selector = self.chat_model_picker(self.session.model(), initial_search);
        self.open_model_picker(selector, None);
    }

    /// A picker of every chat model with a login.
    fn chat_model_picker(
        &self,
        current: Option<Model>,
        initial_search: Option<&str>,
    ) -> ModelSelectorComponent {
        let load_error = self.session.model_registry().error().map(String::from);
        let available = self.session.get_available_models();
        // N14 (decision 3): the marker only. Reads the cached token state, no refresh.
        let expired = expired_providers(&available, |p| self.auth_storage.readiness(p, false));
        let mut selector =
            ModelSelectorComponent::new(current, Ok(available), load_error, initial_search);
        selector.set_expired_providers(expired);
        selector
    }

    fn open_model_picker(&mut self, selector: ModelSelectorComponent, work: Option<Work>) {
        let selector = handle(selector);
        self.set_picker(
            ActivePicker::Model(selector.clone(), work),
            as_component(&selector),
        );
    }

    /// The Models pane, with `at`'s row selected.
    pub(super) fn show_models_pane(&mut self, at: Work) {
        // The pane shows what is on disk now, as the Image tool reads it.
        self.session.settings().reload();
        let pane = handle(ModelsPane::new(self.model_rows(), at));
        self.set_picker(ActivePicker::Models(pane.clone()), as_component(&pane));
    }

    /// The saved list, as written.
    fn saved_models(&self) -> Vec<ScopedModel> {
        self.session.settings().scoped_models().unwrap_or_default()
    }

    /// The chat model of an agent's work: the first in scope, as an agent's model is found.
    fn agent_model(&self, job: Job) -> Option<(Model, Option<String>)> {
        self.session
            .resolved_scoped_models()
            .into_iter()
            .find(|s| s.category.map(Job::of) == Some(job))
            .map(|s| (s.model, s.effort.map(|e| e.as_str().to_string())))
    }

    /// The pane's rows.
    pub(super) fn model_rows(&self) -> Vec<(Work, RowModel)> {
        let saved = self.saved_models();
        let media = self.session.get_available_models_with_media();
        Work::ALL
            .into_iter()
            .map(|work| {
                let row = match work {
                    Work::Main => match self.session.model() {
                        Some(model) => RowModel::Set {
                            effort: model
                                .reasoning
                                .then(|| self.session.thinking_level().as_str().to_string()),
                            id: model.id,
                        },
                        None => RowModel::None {
                            hint: "log in with /login, then pick one".into(),
                        },
                    },
                    Work::Agent(job) => match self.agent_model(job) {
                        Some((model, effort)) => RowModel::Set {
                            id: model.id,
                            effort,
                        },
                        None => match job_entry(&saved, job).filter(|_| !scope_from_flag()) {
                            Some(entry) => RowModel::LoggedOut(short_id(&entry.model)),
                            None => RowModel::SameAsMain,
                        },
                    },
                    Work::Picture => media_row(
                        MediaTool::Image,
                        &saved,
                        &media,
                        MediaTool::Image.enabled(&self.session.settings()),
                    ),
                    Work::Video => media_row(
                        MediaTool::Video,
                        &saved,
                        &media,
                        MediaTool::Video.enabled(&self.session.settings()),
                    ),
                };
                (work, row)
            })
            .collect()
    }

    /// The picker of one row.
    fn show_work_picker(&mut self, work: Work) {
        let chat = |current| {
            self.chat_model_picker(current, None).for_row(PickFor {
                row: work.label().into(),
                ..Default::default()
            })
        };
        let selector = match work {
            Work::Main => chat(self.session.model()),
            Work::Agent(job) => chat(self.agent_model(job).map(|(model, _)| model)),
            Work::Picture => self.media_picker(work, MediaTool::Image),
            Work::Video => self.media_picker(work, MediaTool::Video),
        };
        self.open_model_picker(selector, Some(work));
    }

    /// A picker of every model that can do `tool`'s work, with a login or not.
    fn media_picker(&self, work: Work, tool: MediaTool) -> ModelSelectorComponent {
        let available = self.session.get_available_models_with_media();
        let registry = self.session.model_registry();
        let facts = tool.facts();
        let models: Vec<Model> = facts
            .iter()
            .filter_map(|(name, _)| {
                let (provider, id) = name.split_once('/')?;
                registry.find(provider, id).cloned()
            })
            .collect();
        let logged_out = models
            .iter()
            .filter(|m| {
                !available
                    .iter()
                    .any(|a| a.provider == m.provider && a.id == m.id)
            })
            .map(reference)
            .collect();
        let current = tool.pick(&self.saved_models(), &available).ok();
        ModelSelectorComponent::new(current, Ok(models), None, None).for_row(PickFor {
            row: work.label().into(),
            can: format!("can make {}", tool.makes()),
            facts: facts.into_iter().collect(),
            logged_out,
        })
    }

    /// Writes the list (the project's when the project defines the key, else
    /// global) and applies it to the session. Refused while `--models` is set:
    /// that run's list is the flag, and writing it would put the flag on disk.
    fn save_models(&mut self, entries: &[ScopedModel]) -> Result<(), String> {
        if scope_from_flag() {
            return Err(MODELS_FLAG_NO_SAVE.into());
        }
        SettingsManager::validate_scoped_models(entries)
            .map_err(|error| format!("Not saved: {error}"))?;
        // A picture or video model is never in the chat scope.
        let available = self.session.get_available_models();
        self.session.settings().set_scoped_models(entries);
        self.session
            .set_resolved_scoped_models(resolve_scoped_models(entries, &available));
        self.update_available_provider_count();
        Ok(())
    }

    /// Makes `model` the one for `work`. A picture or video model with no login
    /// asks for it first, and is used once the login is there.
    pub(super) fn use_model(&mut self, work: Work, model: Model) {
        self.session.settings().reload();
        let saved = self.saved_models();
        let name = reference(&model);
        let result = match work {
            Work::Main => {
                self.switch_model(model);
                return;
            }
            Work::Agent(job) => {
                let available = self.session.get_available_models();
                // The effort stays when the new model has it.
                let effort = job_entry(&saved, job)
                    .and_then(|e| e.effort.clone())
                    .filter(|effort| {
                        hoocode_ai_models::get_supported_thinking_levels(&model)
                            .iter()
                            .any(|level| level.as_str() == effort)
                    });
                let main = self.session.model().map(|m| reference(&m));
                self.save_models(&with_job(
                    &saved,
                    job,
                    &name,
                    effort,
                    main.as_deref(),
                    &available,
                ))
            }
            Work::Picture | Work::Video => {
                let signed_in = self
                    .session
                    .get_available_models_with_media()
                    .iter()
                    .any(|m| reference(m) == name);
                if !signed_in && !scope_from_flag() {
                    self.login_for_model(work, model);
                    return;
                }
                let result = self.tag_media_model(&model);
                let tool = MediaTool::for_work(work);
                if result.is_ok() && !tool.enabled(&self.session.settings()) {
                    self.set_media_tool(tool, true);
                }
                result
            }
        };
        match result {
            Ok(()) => self.show_status(&format!("{}: {}", work.label(), model.id)),
            Err(error) => self.show_error(&error),
        }
    }

    /// Steps the effort of `work`'s model.
    fn step_effort(&mut self, work: Work) {
        let result = match work {
            Work::Main => {
                self.session
                    .cycle_thinking_level(hoocode_code_agent_session::CycleDirection::Forward);
                Ok(())
            }
            Work::Agent(job) => match self.agent_model(job) {
                Some((model, effort)) => {
                    let next = next_effort(effort.as_deref(), &model);
                    self.save_models(&with_effort(&self.saved_models(), job, next))
                }
                None => Ok(()),
            },
            Work::Picture | Work::Video => Ok(()),
        };
        if let Err(error) = result {
            self.show_error(&error);
        }
    }

    /// Forgets the model of `work`.
    fn reset_model(&mut self, work: Work) {
        let saved = self.saved_models();
        let main = self.session.model().map(|m| reference(&m));
        let entries = match work {
            Work::Main => return,
            Work::Agent(job) => without_job(&saved, job, main.as_deref()),
            Work::Picture => without_picture(&saved),
            Work::Video => without_video(&saved),
        };
        let now = match work {
            Work::Main | Work::Agent(_) => "same as main chat",
            Work::Picture | Work::Video => "picked for you",
        };
        match self.save_models(&entries) {
            Ok(()) => self.show_status(&format!("{}: {now}", work.label())),
            Err(error) => self.show_error(&error),
        }
    }

    /// Makes `model` the picture model, or the video model when it is one.
    pub(super) fn tag_media_model(&mut self, model: &Model) -> Result<(), String> {
        self.session.settings().reload();
        let saved = self.saved_models();
        let name = reference(model);
        let entries = if model.is_video_only() {
            with_video(&saved, &name)
        } else {
            with_picture(&saved, &name, &self.session.get_available_models())
        };
        self.save_models(&entries)
    }

    /// The model pickers' answers.
    pub(super) fn poll_model_selectors(&mut self) {
        match &self.picker {
            Some(ActivePicker::Model(selector, work)) => {
                let work = *work;
                let event = selector.borrow_mut().take_events().into_iter().next();
                let Some(event) = event else {
                    return;
                };
                self.picker = None;
                self.restore_editor();
                if let ModelSelectorEvent::Select(model) = event {
                    self.use_model(work.unwrap_or(Work::Main), *model);
                }
                // A row's picker goes back to its row, unless a login opened.
                if let Some(work) = work.filter(|_| self.login.is_none()) {
                    self.show_models_pane(work);
                }
            }
            Some(ActivePicker::Models(pane)) => {
                let pane = pane.clone();
                let events = pane.borrow_mut().take_events();
                for event in events {
                    match event {
                        ModelsPaneEvent::Change(work) => {
                            self.show_work_picker(work);
                            return;
                        }
                        ModelsPaneEvent::Effort(work) => self.step_effort(work),
                        ModelsPaneEvent::Reset(work) => self.reset_model(work),
                        ModelsPaneEvent::Close => {
                            self.picker = None;
                            self.restore_editor();
                            return;
                        }
                    }
                    let rows = self.model_rows();
                    pane.borrow_mut().set_rows(rows);
                    self.dirty.set(true);
                }
            }
            _ => {}
        }
    }
}

/// Whether `--models` sets the list for this run.
fn scope_from_flag() -> bool {
    hoocode_code_subagents::instance::scoped_models_override_active()
}

/// The model's own name in a saved `provider/id`.
fn short_id(name: &str) -> String {
    name.split_once('/').map_or(name, |(_, id)| id).to_string()
}

/// The row of a picture or video model.
fn media_row(
    tool: MediaTool,
    saved: &[ScopedModel],
    available: &[Model],
    enabled: bool,
) -> RowModel {
    if !enabled {
        return RowModel::None {
            hint: format!("{} is off in /settings; set one to turn it on", tool.name()),
        };
    }
    let set = saved.iter().find(|e| tool.tagged(e));
    match (tool.pick(saved, available), set) {
        (Ok(model), Some(_)) => RowModel::Set {
            id: short_id(&reference(&model)),
            effort: None,
        },
        (Ok(model), None) => RowModel::Found(model.id),
        (Err(_), Some(entry)) => RowModel::LoggedOut(short_id(&entry.model)),
        (Err(_), None) => RowModel::None {
            hint: format!("set one to turn {} on", tool.makes()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
