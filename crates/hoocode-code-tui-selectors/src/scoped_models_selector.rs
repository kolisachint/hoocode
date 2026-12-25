//! The `/scoped-models` picker, hoocode `components/scoped-models-selector.ts`:
//! which models model cycling steps through, in what order, and with each
//! model's effort and category (scoped models design, decisions 1-3, 9, 17).
//! Changes are session-only until saved.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use hoocode_ai_models::{
    clamp_thinking_level, get_supported_thinking_levels, image_model, video_model,
};
use hoocode_ai_types::{Model, ThinkingLevel};
use hoocode_code_settings::{ImageUse, ModelCategoryName, ScopedModel, VideoUse};
use hoocode_code_tui_keybindings::{key_hint_text, key_text};
use hoocode_code_tui_theme::style_input;
use hoocode_code_tui_widgets::console::{help_rows, query_row, Console};
use hoocode_code_tui_widgets::pane::PaneStyle;
use hoocode_tui_components::{Input, PickerCursor};
use hoocode_tui_fuzzy::fuzzy_filter;
use hoocode_tui_keys::{get_keybindings, matches_key};
use hoocode_tui_ratatui::{Line, Palette, Span, Style};
use hoocode_tui_render::Component;
use hoocode_tui_util::truncate_at_word;

use crate::letter_gate::{is_printable, EscapeAction, LetterGate};

// The effort cycle is the picker's own Tab (`tui.input.tab`): it cycles the
// selected row's effort through the model's levels, then unset. The category
// cycle is `app.models.category` (a bare letter, K-P4).

const MAX_VISIBLE: usize = 8;

/// The hint row's keys before `f1 more`: enter, the category key (or the image
/// key on an image row, see [`State::row_hints`]), save, esc.
const ROW_HINTS: usize = 4;

/// `None` = all enabled (no filter); `Some` = an explicit ordered list of
/// `provider/id`s.
pub type EnabledIds = Option<Vec<String>>;

fn is_enabled(enabled: &EnabledIds, id: &str) -> bool {
    enabled
        .as_ref()
        .is_none_or(|ids| ids.iter().any(|i| i == id))
}

/// `toggle`: the first toggle from all-enabled keeps only that model.
pub fn toggle(enabled: &EnabledIds, id: &str) -> EnabledIds {
    let Some(ids) = enabled else {
        return Some(vec![id.to_string()]);
    };
    let mut ids = ids.clone();
    match ids.iter().position(|i| i == id) {
        Some(index) => {
            ids.remove(index);
        }
        None => ids.push(id.to_string()),
    }
    Some(ids)
}

/// `enableAll`: `targets` (default every model) on; all on reads as `None`.
pub fn enable_all(enabled: &EnabledIds, all: &[String], targets: Option<&[String]>) -> EnabledIds {
    let ids = enabled.as_ref()?;
    let mut result = ids.clone();
    for id in targets.unwrap_or(all) {
        if !result.contains(id) {
            result.push(id.clone());
        }
    }
    (result.len() != all.len()).then_some(result)
}

/// `clearAll`: `targets` (default every enabled model) off.
pub fn clear_all(enabled: &EnabledIds, all: &[String], targets: Option<&[String]>) -> EnabledIds {
    match enabled {
        None => Some(match targets {
            Some(targets) => all
                .iter()
                .filter(|id| !targets.contains(id))
                .cloned()
                .collect(),
            None => Vec::new(),
        }),
        Some(ids) => {
            let targets: HashSet<&String> = targets.unwrap_or(ids).iter().collect();
            Some(
                ids.iter()
                    .filter(|id| !targets.contains(id))
                    .cloned()
                    .collect(),
            )
        }
    }
}

/// `move`: swap `id` with its neighbour `delta` away, when there is one.
pub fn move_id(enabled: &EnabledIds, id: &str, delta: isize) -> EnabledIds {
    let ids = enabled.as_ref()?;
    let mut list = ids.clone();
    if let Some(index) = list.iter().position(|i| i == id) {
        let target = index as isize + delta;
        if target >= 0 && (target as usize) < list.len() {
            list.swap(index, target as usize);
        }
    }
    Some(list)
}

/// `getSortedIds`: the enabled models in their order, then the rest.
fn sorted_ids(enabled: &EnabledIds, all: &[String]) -> Vec<String> {
    let Some(ids) = enabled else {
        return all.to_vec();
    };
    let set: HashSet<&String> = ids.iter().collect();
    ids.iter()
        .cloned()
        .chain(all.iter().filter(|id| !set.contains(id)).cloned())
        .collect()
}

/// The thinking levels a model supports, lowest first (decision 17).
pub fn effort_levels(model: &Model) -> Vec<&'static str> {
    get_supported_thinking_levels(model)
        .iter()
        .map(ThinkingLevel::as_str)
        .collect()
}

/// Parses a saved effort name and clamps it to what the model supports.
fn clamp_saved_effort(effort: &str, model: &Model) -> Option<String> {
    let level = match effort {
        "off" => ThinkingLevel::Off,
        "minimal" => ThinkingLevel::Minimal,
        "low" => ThinkingLevel::Low,
        "medium" => ThinkingLevel::Medium,
        "high" => ThinkingLevel::High,
        "xhigh" => ThinkingLevel::XHigh,
        "max" => ThinkingLevel::Max,
        _ => return None,
    };
    Some(clamp_thinking_level(model, &level).as_str().to_string())
}

/// The effort after `current` in `levels`; past the last level it is unset
/// (`None`). An unset or unknown `current` starts at the first level.
pub fn next_effort(current: Option<&str>, levels: &[&str]) -> Option<String> {
    match current.and_then(|c| levels.iter().position(|l| *l == c)) {
        Some(index) => levels.get(index + 1).map(|l| l.to_string()),
        None => levels.first().map(|l| l.to_string()),
    }
}

/// The category after `current`: none, cheap, fast, standard, capable, then none.
pub fn next_category(current: Option<ModelCategoryName>) -> Option<ModelCategoryName> {
    match current {
        None => ModelCategoryName::ALL.first().copied(),
        Some(category) => ModelCategoryName::ALL
            .iter()
            .position(|t| *t == category)
            .and_then(|index| ModelCategoryName::ALL.get(index + 1).copied()),
    }
}

/// What a row carries besides its enabled state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Extras {
    effort: Option<String>,
    category: Option<ModelCategoryName>,
    alias: Option<String>,
    /// The `Image` tag: `Also` while the row is on for chat, `Only` while it is not.
    image: Option<ImageUse>,
    /// The `Video` tag. A video model is never on for chat.
    video: Option<VideoUse>,
}

/// Keeps every image tag in step with the enabled set: a tagged row is `Also`
/// while it is on for chat and `Only` while it is not. Called after each change.
fn sync_image_tags(state: &mut State) {
    let enabled = &state.enabled;
    for (id, extras) in state.extras.iter_mut() {
        if extras.image.is_some() {
            let image_only = state.models.get(id).is_some_and(Model::is_image_only);
            extras.image = Some(if !image_only && is_enabled(enabled, id) {
                ImageUse::Also
            } else {
                ImageUse::Only
            });
        }
    }
}

/// What the model puts out, as a dim fact: the image tag, or `text + image`
/// for a verified image model. Text-only models have none.
fn output_fact(item: &Item) -> Option<&'static str> {
    if item.extras.video.is_some() {
        return Some("video model");
    }
    if item.model.is_video_only() {
        return video_model(&item.model.provider, &item.model.id).map(|_| "video only");
    }
    match item.extras.image {
        Some(ImageUse::Also) => Some("image model"),
        Some(ImageUse::Only) => Some("image model only"),
        None => image_model(&item.model.provider, &item.model.id).map(|_| {
            if item.model.is_image_only() {
                "image only"
            } else {
                "text + image"
            }
        }),
    }
}

/// The search. A query of three characters or more that is part of a model's
/// output fact (`image`, `text`) lists those models first, in list order. The
/// rest follow in `fuzzy_filter` order of their provider and id, as before. A
/// shorter query matches the provider and id only.
fn search(items: &[Item], query: &str) -> Vec<Item> {
    let needle = query.trim().to_lowercase();
    let (mut found, rest): (Vec<Item>, Vec<Item>) = if needle.chars().count() >= 3 {
        items
            .iter()
            .cloned()
            .partition(|i| output_fact(i).is_some_and(|fact| fact.to_lowercase().contains(&needle)))
    } else {
        (Vec::new(), items.to_vec())
    };
    found.extend(fuzzy_filter(&rest, query, |i| {
        format!("{} {}", i.model.id, i.model.provider)
    }));
    found
}

#[derive(Clone)]
struct Item {
    full_id: String,
    model: Model,
    enabled: bool,
    extras: Extras,
}

/// What the picker asks its owner to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopedModelsEvent {
    /// The enabled set or order changed (session-only).
    Change(EnabledIds),
    /// Save these entries to `scopedModels`: order is the priority, and each
    /// entry carries its effort, category and alias.
    Persist(Vec<ScopedModel>),
    Cancel,
}

struct State {
    models: HashMap<String, Model>,
    all: Vec<String>,
    enabled: EnabledIds,
    /// Per model, kept even while the model is disabled, so re-enabling it in
    /// the same session restores its effort and category.
    /// `all` without the image-only models: the ones that can be on.
    chat: Vec<String>,
    extras: HashMap<String, Extras>,
    filtered: Vec<Item>,
    cursor: PickerCursor,
    dirty: bool,
    /// A one-line note for the bottom row, cleared by the next key.
    notice: Option<String>,
}

impl State {
    fn build_items(&self) -> Vec<Item> {
        // IDs whose model is gone (e.g. after logout) drop out.
        sorted_ids(&self.enabled, &self.all)
            .into_iter()
            .filter_map(|id| {
                let model = self.models.get(&id)?.clone();
                Some(Item {
                    enabled: !model.is_media_only() && is_enabled(&self.enabled, &id),
                    extras: self.extras.get(&id).cloned().unwrap_or_default(),
                    full_id: id,
                    model,
                })
            })
            .collect()
    }

    /// The title facts: how many models are on, and whether the changes
    /// are saved.
    fn count_text(&self) -> String {
        let on = match &self.enabled {
            None => format!("all {} on", self.chat.len()),
            Some(ids) => format!("{} of {} on", ids.len(), self.chat.len()),
        };
        if self.dirty {
            format!("{on} · unsaved, this session only")
        } else {
            format!("{on} · this session only")
        }
    }

    /// The image key's hint: tag the selected row, or untag it.
    fn image_hint() -> (String, String) {
        (key_text("app.models.image"), "image model".to_string())
    }

    /// The video key's hint: tag the selected row, or untag it.
    fn video_hint() -> (String, String) {
        (key_text("app.models.video"), "video model".to_string())
    }

    /// Every key the picker answers to, in hint order. The hint row shows the
    /// first [`ROW_HINTS`] and `f1 more`; `f1` lists them all.
    fn all_hints() -> Vec<(String, String)> {
        let pair = |key: String, action: &str| (key, action.to_string());
        vec![
            pair(key_text("tui.select.confirm"), "on / off"),
            pair(key_text("app.models.category"), "category"),
            pair(key_text("app.models.save"), "save to settings"),
            pair(key_hint_text("tui.select.cancel"), "close"),
            pair(key_text("app.list.search"), "search"),
            pair(key_hint_text("tui.input.tab"), "effort"),
            pair(key_text("app.models.enableAll"), "all on"),
            pair(key_text("app.models.clearAll"), "all off"),
            pair(key_text("app.models.toggleProvider"), "provider"),
            pair(
                format!(
                    "{}/{}",
                    key_text("app.models.reorderUp"),
                    key_text("app.models.reorderDown")
                ),
                "reorder",
            ),
            Self::image_hint(),
            Self::video_hint(),
        ]
    }

    /// The hint row: the first [`ROW_HINTS`] of [`State::all_hints`]. On a row
    /// that is a verified image model or already tagged, the image key takes
    /// the category's place, so a user sees it without `f1`.
    fn row_hints(&self) -> Vec<(String, String)> {
        let mut row: Vec<(String, String)> =
            Self::all_hints().into_iter().take(ROW_HINTS).collect();
        if self.selected_image_row() {
            row[1] = Self::image_hint();
        } else if self.selected_video_row() {
            row[1] = Self::video_hint();
        }
        row
    }

    /// Whether the selected row is a verified video model or carries the tag.
    fn selected_video_row(&self) -> bool {
        self.filtered
            .get(self.cursor.selected())
            .is_some_and(|item| {
                item.extras.video.is_some()
                    || video_model(&item.model.provider, &item.model.id).is_some()
            })
    }

    /// Whether the selected row is a verified image model or carries the tag.
    fn selected_image_row(&self) -> bool {
        self.filtered
            .get(self.cursor.selected())
            .is_some_and(|item| {
                item.extras.image.is_some()
                    || image_model(&item.model.provider, &item.model.id).is_some()
            })
    }

    /// The selected row's facts after the `on`: the set alias, effort
    /// and category, each its own `·` fact.
    fn row_facts(item: &Item, pal: &Palette) -> Vec<(String, Style)> {
        let mut facts = Vec::new();
        if let Some(alias) = &item.extras.alias {
            facts.push((format!("alias {alias}"), pal.dim()));
        }
        if let Some(effort) = &item.extras.effort {
            facts.push((format!("effort {effort}"), pal.dim()));
        }
        if let Some(category) = item.extras.category {
            facts.push((category.as_str().to_string(), pal.dim()));
        }
        facts
    }

    /// The pane rows: `● id  provider · on · alias · effort · category`. The
    /// mark carries the switch (`●` on, `○` off) so it never reads as colour
    /// alone; `on`/`off` keeps its ink/dim colour. The provider and `on`/`off`
    /// are primary and never drop. The extras (alias, effort, category) are
    /// secondary and drop right-to-left before the id cuts, so the id stays
    /// whole and the same id from two providers reads as two rows. Full facts
    /// only on the selected row. Returns the rows and the selection in them.
    fn console_rows(&self, row_width: usize) -> (Vec<Line<'static>>, Option<usize>) {
        let pal = Palette::current();
        let window = self.cursor.window();
        let selected = self.cursor.selected();
        let rows = window
            .clone()
            .map(|i| {
                let item = &self.filtered[i];
                let on = item.enabled;
                let primary = vec![
                    (item.model.provider.clone(), pal.dim()),
                    (
                        if on {
                            "on".to_string()
                        } else {
                            "off".to_string()
                        },
                        if on { pal.ink() } else { pal.dim() },
                    ),
                ];
                // The output fact rides on every row and drops last; the selected
                // row's own facts follow it.
                let mut secondary: Vec<(String, Style)> = output_fact(item)
                    .map(|fact| (fact.to_string(), pal.dim()))
                    .into_iter()
                    .collect();
                if i == selected {
                    secondary.extend(Self::row_facts(item, &pal));
                }
                crate::framed_list::picker_row(
                    on,
                    &item.model.id,
                    "",
                    primary,
                    secondary,
                    row_width,
                    &pal,
                )
            })
            .collect();
        (rows, window.clone().position(|i| i == selected))
    }
}

/// `ScopedModelsSelectorComponent`.
pub struct ScopedModelsSelectorComponent {
    search: Rc<RefCell<Input>>,
    state: Rc<RefCell<State>>,
    events: Vec<ScopedModelsEvent>,
    /// The picker has focus: the filter caret draws while set.
    focused: bool,
    /// The full key list shows (`f1`).
    help: bool,
    /// List mode or typing mode (see [`LetterGate`]).
    gate: LetterGate,
}

impl ScopedModelsSelectorComponent {
    /// `scoped` is the saved list in priority order (`None` or empty: every
    /// model enabled). Entries name concrete `provider/id`s; unknown models are
    /// dropped, and an effort the model does not support is clamped (decision 17).
    pub fn new(all_models: Vec<Model>, scoped: Option<Vec<ScopedModel>>) -> Self {
        let mut models = HashMap::new();
        let mut all = Vec::new();
        for model in all_models {
            let full_id = format!("{}/{}", model.provider, model.id);
            all.push(full_id.clone());
            models.insert(full_id, model);
        }
        let mut extras: HashMap<String, Extras> = HashMap::new();
        let mut enabled_ids: Vec<String> = Vec::new();
        for entry in scoped.unwrap_or_default() {
            let Some(model) = models.get(&entry.model) else {
                continue;
            };
            // An `only` entry is an image tag, not chat scope: it does not enable
            // the row. With no chat entries left, every model is on (the default).
            if entry.is_chat() && !model.is_media_only() && !enabled_ids.contains(&entry.model) {
                enabled_ids.push(entry.model.clone());
            }
            // A model named twice keeps its first entry's settings and the tag of either.
            if let Some(existing) = extras.get_mut(&entry.model) {
                existing.image = existing.image.or(entry.image);
                existing.video = existing.video.or(entry.video);
                continue;
            }
            let effort = entry
                .effort
                .as_deref()
                .and_then(|effort| clamp_saved_effort(effort, model));
            extras.insert(
                entry.model,
                Extras {
                    effort,
                    category: entry.category,
                    alias: entry.alias,
                    image: entry.image,
                    video: entry.video,
                },
            );
        }
        let chat = all
            .iter()
            .filter(|id| !models[*id].is_media_only())
            .cloned()
            .collect();
        let mut state = State {
            models,
            all,
            chat,
            enabled: (!enabled_ids.is_empty()).then_some(enabled_ids),
            extras,
            filtered: Vec::new(),
            cursor: PickerCursor::new(0, MAX_VISIBLE),
            dirty: false,
            notice: None,
        };
        sync_image_tags(&mut state);
        state.filtered = state.build_items();
        state.cursor.reset(state.filtered.len());

        let mut input = Input::new();
        style_input(&mut input);
        let search = Rc::new(RefCell::new(input));
        let state = Rc::new(RefCell::new(state));
        Self {
            search,
            state,
            events: Vec::new(),
            focused: false,
            help: false,
            gate: LetterGate::default(),
        }
    }

    /// Events since the last call.
    pub fn take_events(&mut self) -> Vec<ScopedModelsEvent> {
        std::mem::take(&mut self.events)
    }

    fn query(&self) -> String {
        self.search.borrow().get_value().to_string()
    }

    /// `refresh`: rebuild the rows and the footer.
    fn refresh(&mut self) {
        let query = self.query();
        let mut state = self.state.borrow_mut();
        let items = state.build_items();
        state.filtered = if query.is_empty() {
            items
        } else {
            search(&items, &query)
        };
        let len = state.filtered.len();
        state.cursor.set_query(len);
    }

    /// Clears the search. The cursor stays on the model it was on: the same
    /// index would name another model in the full list.
    fn clear_query(&mut self) {
        let kept = {
            let state = self.state.borrow();
            state
                .filtered
                .get(state.cursor.selected())
                .map(|i| i.full_id.clone())
        };
        self.search.borrow_mut().set_value("");
        self.refresh();
        if let Some(id) = kept {
            let mut state = self.state.borrow_mut();
            if let Some(index) = state.filtered.iter().position(|i| i.full_id == id) {
                state.cursor.select(index);
            }
        }
    }

    fn notify_change(&mut self) {
        let enabled = self.state.borrow().enabled.clone();
        self.events.push(ScopedModelsEvent::Change(enabled));
    }

    /// Set a new enabled set: marked unsaved, redrawn, reported.
    fn apply(&mut self, enabled: EnabledIds) {
        {
            let mut state = self.state.borrow_mut();
            state.enabled = enabled;
            sync_image_tags(&mut state);
            state.dirty = true;
        }
        self.refresh();
        self.notify_change();
    }

    /// Edits the selected row's effort or category: marked unsaved and redrawn.
    /// Not reported as a `Change`, since the enabled set did not move.
    fn edit_selected(&mut self, edit: impl FnOnce(&mut Extras, &Model)) {
        {
            let mut state = self.state.borrow_mut();
            let Some(item) = state.filtered.get(state.cursor.selected()).cloned() else {
                return;
            };
            let extras = state.extras.entry(item.full_id).or_default();
            edit(extras, &item.model);
            state.dirty = true;
        }
        self.refresh();
    }

    /// The entries to save: the enabled models in priority order, each with its
    /// effort, category, alias and image tag. An `only` entry names a tagged row
    /// that is off for chat. With every model on and no effort, category or
    /// alias, that is no scope, so the list is empty (the clear); with every
    /// model on and only image tags, the list holds those tags as `only` entries
    /// alone, which leaves chat on all models.
    fn persisted_entries(&self) -> Vec<ScopedModel> {
        let state = self.state.borrow();
        let entry = |id: &str| {
            let extras = state.extras.get(id).cloned().unwrap_or_default();
            ScopedModel {
                model: id.to_string(),
                effort: extras.effort,
                category: extras.category,
                alias: extras.alias,
                image: extras.image,
                video: extras.video,
            }
        };
        let ids: Vec<String> = match &state.enabled {
            Some(ids) => ids.clone(),
            None => state.chat.clone(),
        };
        let mut entries: Vec<ScopedModel> = ids
            .iter()
            .filter(|id| state.models.contains_key(*id))
            .map(|id| entry(id))
            .collect();
        for id in &state.all {
            let off_chat = !entries.iter().any(|e| &e.model == id);
            let tagged = state
                .extras
                .get(id)
                .is_some_and(|e| e.image.is_some() || e.video.is_some());
            if off_chat && tagged {
                // A media entry is not part of the tiers, so it never keeps a category.
                let kept = entry(id);
                entries.push(ScopedModel {
                    image: kept.image.map(|_| ImageUse::Only),
                    category: None,
                    ..kept
                });
            }
        }
        // Chat is every model in list order with no effort, category or alias:
        // that is no list. Then only the image tags are saved, as `only` entries
        // (a list of `only` entries alone still means all models for chat).
        let chat: Vec<&ScopedModel> = entries.iter().filter(|e| e.is_chat()).collect();
        let plain_chat = chat
            .iter()
            .all(|e| e.effort.is_none() && e.category.is_none() && e.alias.is_none())
            && chat.iter().map(|e| &e.model).eq(state.chat.iter());
        if plain_chat {
            return entries
                .into_iter()
                .filter(|e| e.image.is_some() || e.video.is_some())
                .map(|e| ScopedModel {
                    image: e.image.map(|_| ImageUse::Only),
                    category: None,
                    ..e
                })
                .collect();
        }
        entries
    }

    /// `app.models.image`: tags the selected row as the image model, or untags
    /// it. One row holds the tag, so tagging moves it. Only verified models
    /// take it.
    fn tag_selected(&mut self) {
        let mut state = self.state.borrow_mut();
        let Some(item) = state.filtered.get(state.cursor.selected()).cloned() else {
            return;
        };
        let id = item.full_id.clone();
        if state.extras.get(&id).is_some_and(|e| e.image.is_some()) {
            if let Some(extras) = state.extras.get_mut(&id) {
                extras.image = None;
            }
        } else if image_model(&item.model.provider, &item.model.id).is_none() {
            let (image, save) = (key_text("app.models.image"), key_text("app.models.save"));
            state.notice = Some(format!(
                "Not verified for images. Search \"image\", pick one, esc twice, then {image}, then {save}."
            ));
            return;
        } else {
            for extras in state.extras.values_mut() {
                extras.image = None;
            }
            state.extras.entry(id).or_default().image = Some(ImageUse::Also);
            sync_image_tags(&mut state);
        }
        state.dirty = true;
        drop(state);
        self.refresh();
    }

    /// `app.models.video`: tags the selected row as the video model, or untags it. One row
    /// holds the tag, so tagging moves it. Only verified models take it.
    fn tag_video(&mut self) {
        let mut state = self.state.borrow_mut();
        let Some(item) = state.filtered.get(state.cursor.selected()).cloned() else {
            return;
        };
        let id = item.full_id.clone();
        if state.extras.get(&id).is_some_and(|e| e.video.is_some()) {
            if let Some(extras) = state.extras.get_mut(&id) {
                extras.video = None;
            }
        } else if video_model(&item.model.provider, &item.model.id).is_none() {
            let (video, save) = (key_text("app.models.video"), key_text("app.models.save"));
            state.notice = Some(format!(
                "Not verified for video. Search \"video\", pick one, esc twice, then {video}, then {save}."
            ));
            return;
        } else {
            for extras in state.extras.values_mut() {
                extras.video = None;
            }
            state.extras.entry(id).or_default().video = Some(VideoUse::Only);
        }
        state.dirty = true;
        drop(state);
        self.refresh();
    }

    /// The filtered ids when a search is active (the bulk keys act on those).
    fn search_targets(&self) -> Option<Vec<String>> {
        if self.query().is_empty() {
            return None;
        }
        Some(
            self.state
                .borrow()
                .filtered
                .iter()
                .map(|i| i.full_id.clone())
                .collect(),
        )
    }
}

impl Component for ScopedModelsSelectorComponent {
    /// The Scoped models pane: one row per model with its `on` / `off`,
    /// the selected row's facts after it, the filter row and the hint row.
    /// Keys, filtering and events are unchanged.
    fn render(&mut self, width: u16) -> Vec<String> {
        let pal = Palette::current();
        let state = self.state.borrow();
        let mut console = Console::new("Scoped models · /scoped-models", state.count_text());
        console.query = Some(query_row(&self.query(), self.focused));
        // Rows are built to the list width (no detail column splits here).
        let row_width = console.row_width(width as usize);
        let (rows, selected) = state.console_rows(row_width);
        console.rows = rows;
        console.selected = selected;
        if let Some(notice) = &state.notice {
            // One row. A bottom row is padded a cell at each side of the pane, and the
            // monochrome frame takes two more; a notice wider than that is cut with `…` at a word.
            let frame = if PaneStyle::current().mono { 2 } else { 0 };
            let budget = (width as usize).saturating_sub(frame + 2);
            let text = truncate_at_word(&format!(" {notice}"), budget);
            console.bottom = vec![Line::from(vec![Span::styled(text, pal.dim())])];
        } else if state.filtered.is_empty() {
            console.bottom = vec![Line::from(vec![Span::styled(
                "No matching models".to_string(),
                pal.dim(),
            )])];
        } else if let Some(footer) = state.cursor.footer() {
            console.bottom = vec![Line::from(vec![Span::styled(
                format!("  {footer}"),
                pal.dim(),
            )])];
        }
        let all = State::all_hints();
        let pairs: Vec<(&str, &str)> = all.iter().map(|(k, a)| (k.as_str(), a.as_str())).collect();
        if self.help {
            console.bottom.extend(help_rows(&pairs));
        }
        let row = state.row_hints();
        let row_pairs: Vec<(&str, &str)> =
            row.iter().map(|(k, a)| (k.as_str(), a.as_str())).collect();
        console.set_hints(&row_pairs, true);
        console.render(width as usize)
    }

    fn handle_input(&mut self, data: &str) {
        let kb = get_keybindings();
        self.state.borrow_mut().notice = None;
        // Bare letters act in list mode only. `/` opens typing mode, where they type.
        let query_empty = self.query().is_empty();
        let bare = self.gate.lists(query_empty);
        if matches_key(data, "f1") || (bare && kb.matches(data, "app.list.help")) {
            self.help = !self.help;
            return;
        }
        let navigated = self.state.borrow_mut().cursor.handle_query_key(data, &kb);
        if navigated {
            return;
        }
        if bare {
            let step = if kb.matches(data, "app.list.down") {
                Some(1)
            } else if kb.matches(data, "app.list.up") {
                Some(-1)
            } else {
                None
            };
            if let Some(delta) = step {
                self.state.borrow_mut().cursor.step(delta);
                return;
            }
            if kb.matches(data, "app.list.close") {
                self.events.push(ScopedModelsEvent::Cancel);
                return;
            }
            if kb.matches(data, "app.list.search") {
                self.gate.start_typing();
                return;
            }
        }

        let reorder_up = kb.matches(data, "app.models.reorderUp");
        let reorder_down = kb.matches(data, "app.models.reorderDown");
        if reorder_up || reorder_down {
            let (enabled, item, selected) = {
                let state = self.state.borrow();
                (
                    state.enabled.clone(),
                    state
                        .filtered
                        .get(state.cursor.selected())
                        .map(|i| i.full_id.clone()),
                    state.cursor.selected(),
                )
            };
            let (Some(ids), Some(item)) = (&enabled, item) else {
                return;
            };
            let Some(index) = ids.iter().position(|i| *i == item) else {
                return;
            };
            let delta: isize = if reorder_up { -1 } else { 1 };
            let target = index as isize + delta;
            if target >= 0 && (target as usize) < ids.len() {
                let target = (selected as isize + delta).max(0) as usize;
                self.state.borrow_mut().cursor.select(target);
                self.apply(move_id(&enabled, &item, delta));
            }
            return;
        }

        if kb.matches(data, "tui.select.confirm") {
            let (enabled, item) = {
                let state = self.state.borrow();
                (
                    state.enabled.clone(),
                    state
                        .filtered
                        .get(state.cursor.selected())
                        .map(|i| i.full_id.clone()),
                )
            };
            if let Some(item) = item {
                if !self.state.borrow().chat.contains(&item) {
                    let video = self
                        .state
                        .borrow()
                        .models
                        .get(&item)
                        .is_some_and(Model::is_video_only);
                    let (kind, key) = if video {
                        ("Video", key_text("app.models.video"))
                    } else {
                        ("Image", key_text("app.models.image"))
                    };
                    self.state.borrow_mut().notice = Some(format!(
                        "{kind} only, not a chat model. Press {key} to tag it."
                    ));
                    return;
                }
                self.apply(toggle(&enabled, &item));
            }
            return;
        }

        let enable = bare && kb.matches(data, "app.models.enableAll");
        if enable || (bare && kb.matches(data, "app.models.clearAll")) {
            let targets = self.search_targets();
            let next = {
                let state = self.state.borrow();
                let targets = targets.map(|mut ids| {
                    ids.retain(|id| state.chat.contains(id));
                    ids
                });
                if enable {
                    enable_all(&state.enabled, &state.chat, targets.as_deref())
                } else {
                    clear_all(&state.enabled, &state.chat, targets.as_deref())
                }
            };
            self.apply(next);
            return;
        }

        if bare && kb.matches(data, "app.models.toggleProvider") {
            let next = {
                let state = self.state.borrow();
                state.filtered.get(state.cursor.selected()).map(|item| {
                    let provider = &item.model.provider;
                    let ids: Vec<String> = state
                        .chat
                        .iter()
                        .filter(|id| &state.models[*id].provider == provider)
                        .cloned()
                        .collect();
                    if ids.is_empty() {
                        state.enabled.clone()
                    } else if ids.iter().all(|id| is_enabled(&state.enabled, id)) {
                        clear_all(&state.enabled, &state.chat, Some(&ids))
                    } else {
                        enable_all(&state.enabled, &state.chat, Some(&ids))
                    }
                })
            };
            if let Some(next) = next {
                self.apply(next);
            }
            return;
        }

        if kb.matches(data, "tui.input.tab") {
            self.edit_selected(|extras, model| {
                let levels = effort_levels(model);
                extras.effort = next_effort(extras.effort.as_deref(), &levels);
            });
            return;
        }

        if bare && kb.matches(data, "app.models.category") {
            self.edit_selected(|extras, _| extras.category = next_category(extras.category));
            return;
        }

        if bare && kb.matches(data, "app.models.image") {
            self.tag_selected();
            return;
        }

        if bare && kb.matches(data, "app.models.video") {
            self.tag_video();
            return;
        }

        if bare && kb.matches(data, "app.models.save") {
            let entries = self.persisted_entries();
            {
                let mut state = self.state.borrow_mut();
                state.dirty = false;
            }
            self.events.push(ScopedModelsEvent::Persist(entries));
            return;
        }

        if matches_key(data, "ctrl+c") {
            if query_empty {
                self.events.push(ScopedModelsEvent::Cancel);
            } else {
                self.clear_query();
            }
            return;
        }

        if matches_key(data, "escape") {
            match self.gate.escape(query_empty) {
                EscapeAction::ClearQuery => self.clear_query(),
                EscapeAction::LeaveTyping => {}
                EscapeAction::Close => self.events.push(ScopedModelsEvent::Cancel),
            }
            return;
        }

        // In list mode a printable key with no key of its own does nothing.
        if bare && is_printable(data) {
            return;
        }

        self.search.borrow_mut().handle_input_with(data, &kb);
        self.refresh();
    }

    fn invalidate(&mut self) {
        self.search.borrow_mut().invalidate();
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        self.search.borrow_mut().set_focused(focused);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(model: Model) -> Item {
        Item {
            full_id: format!("{}/{}", model.provider, model.id),
            model,
            enabled: true,
            extras: Extras::default(),
        }
    }

    /// Queries that match no output fact rank exactly as the provider and id
    /// text ranks them, over the whole catalog.
    #[test]
    fn a_search_that_matches_no_fact_ranks_as_before() {
        let items: Vec<Item> = hoocode_ai_models::get_providers()
            .into_iter()
            .flat_map(hoocode_ai_models::get_models)
            .map(|m| item(m.clone()))
            .collect();
        for query in [
            "gpt",
            "openai",
            "codex",
            "luna",
            "grok-4",
            "gpt-5",
            "openrouter/",
            "zzq",
        ] {
            let before = fuzzy_filter(&items, query, |i| {
                format!("{} {}", i.model.id, i.model.provider)
            });
            let after = search(&items, query);
            let ids = |v: &[Item]| v.iter().map(|i| i.full_id.clone()).collect::<Vec<_>>();
            assert_eq!(ids(&after), ids(&before), "query {query:?}");
        }
    }

    /// A query that matches a fact ranks those models first, in the order
    /// the fact ranks them, and lists each model once.
    #[test]
    fn a_fact_match_comes_first_and_is_listed_once() {
        let items: Vec<Item> = hoocode_ai_models::get_providers()
            .into_iter()
            .flat_map(hoocode_ai_models::get_models)
            .map(|m| item(m.clone()))
            .collect();
        let found = search(&items, "image");
        let verified = hoocode_ai_models::image_models().len();
        assert!(found.len() > verified);
        assert!(found[..verified].iter().all(|i| output_fact(i).is_some()));
        let mut ids: Vec<&str> = found.iter().map(|i| i.full_id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), found.len());
    }
}
