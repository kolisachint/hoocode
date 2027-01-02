//! The `/settings` pane and the changes it applies.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use hoocode_ai_models::{image_models, video_models};
use hoocode_ai_types::{Model, Transport};
use hoocode_code_agent_session::ToolSource;
use hoocode_code_models::{parse_thinking_level, pick_image_model, pick_video_model};
use hoocode_code_settings::platform_targets::{get_workspace_platforms, set_platforms};
use hoocode_code_settings::{EditorBorder, ScopedModel, SettingsManager};
use hoocode_code_tools::light::{measure_prompt_surface, measure_tool_schema_tokens};
use hoocode_code_tui_selectors::settings_selector::{
    SettingsChange, SettingsConfig, SettingsSelectorComponent, ToolGroupInfo, ToolToggleInfo,
};
use hoocode_code_tui_theme::get_available_themes;
use hoocode_code_tui_theme::set_theme;
use hoocode_tui_components::FrameBorderStyle;
use hoocode_tui_images::get_capabilities;

use crate::input_frame::set_input_frame_border;

use super::models::MODELS_FLAG_NO_SAVE;
use super::*;

/// The tools that have their own switch and model: `Image` (`enableImage`) and `Video`
/// (`enableVideo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MediaTool {
    Image,
    Video,
}

impl MediaTool {
    /// The tool's name in the tool list (`hoocode-code-tool-image`).
    pub(super) fn name(self) -> &'static str {
        match self {
            MediaTool::Image => "Image",
            MediaTool::Video => "Video",
        }
    }

    fn word(self) -> &'static str {
        match self {
            MediaTool::Image => "image",
            MediaTool::Video => "video",
        }
    }

    fn of(name: &str) -> Option<Self> {
        [MediaTool::Image, MediaTool::Video]
            .into_iter()
            .find(|tool| tool.name() == name)
    }

    /// The merged `enableImage` / `enableVideo`.
    pub(super) fn enabled(self, settings: &SettingsManager) -> bool {
        match self {
            MediaTool::Image => settings.enable_image(),
            MediaTool::Video => settings.enable_video(),
        }
    }

    /// The saved tag names a model that can be used now.
    pub(super) fn pick(self, saved: &[ScopedModel], available: &[Model]) -> Result<Model, String> {
        match self {
            MediaTool::Image => pick_image_model(saved, available),
            MediaTool::Video => pick_video_model(saved, available),
        }
    }

    /// The verified models with a login, as picker rows.
    fn rows(self, available: &[Model]) -> Vec<String> {
        match self {
            MediaTool::Image => image_model_rows(available),
            MediaTool::Video => video_model_rows(available),
        }
    }

    /// What it makes, as a title names it.
    pub(super) fn makes(self) -> &'static str {
        match self {
            MediaTool::Image => "pictures",
            MediaTool::Video => "video",
        }
    }

    /// The tool of a `/model` row; the chat rows have none, and read as `Image`.
    pub(super) fn for_work(work: Work) -> Self {
        match work {
            Work::Video => MediaTool::Video,
            _ => MediaTool::Image,
        }
    }

    /// Whether a saved entry names this tool's model.
    pub(super) fn tagged(self, entry: &ScopedModel) -> bool {
        match self {
            MediaTool::Image => entry.image.is_some(),
            MediaTool::Video => entry.video.is_some(),
        }
    }

    /// What each verified model can do, by `provider/id`, in order of preference.
    pub(super) fn facts(self) -> Vec<(String, String)> {
        match self {
            MediaTool::Image => image_models()
                .iter()
                .map(|m| {
                    let mut fact = if m.edit { "create, edit" } else { "create" }.to_string();
                    if let Some(size) = m.resolutions.last().filter(|_| m.resolutions.len() > 1) {
                        fact.push_str(&format!(" · up to {size}"));
                    }
                    (format!("{}/{}", m.provider, m.id), fact)
                })
                .collect(),
            MediaTool::Video => video_models()
                .iter()
                .map(|m| {
                    let from = if m.from_image {
                        " · from text or a picture"
                    } else {
                        ""
                    };
                    let fact = format!("up to {} s · {}{from}", m.max_seconds, m.resolution);
                    (format!("{}/{}", m.provider, m.id), fact)
                })
                .collect(),
        }
    }

    /// The providers of the verified models.
    fn providers(self) -> String {
        match self {
            MediaTool::Image => or_list(image_models().iter().map(|m| m.provider.as_str())),
            MediaTool::Video => or_list(video_models().iter().map(|m| m.provider.as_str())),
        }
    }
}

/// The verified video models the user has a login for, as picker rows (`provider/id`).
pub(super) fn video_model_rows(available: &[Model]) -> Vec<String> {
    video_models()
        .iter()
        .filter(|vm| {
            available
                .iter()
                .any(|m| m.provider == vm.provider && m.id == vm.id)
        })
        .map(|vm| format!("{}/{}", vm.provider, vm.id))
        .collect()
}

/// The picker's suffix for a verified image model that cannot edit.
const CREATE_ONLY: &str = " (create only)";

/// The verified image models the user has a login for, as picker rows:
/// `provider/id`, with [`CREATE_ONLY`] for a model that cannot edit.
pub(super) fn image_model_rows(available: &[Model]) -> Vec<String> {
    image_models()
        .iter()
        .filter(|im| {
            available
                .iter()
                .any(|m| m.provider == im.provider && m.id == im.id)
        })
        .map(|im| {
            let reference = format!("{}/{}", im.provider, im.id);
            if im.edit {
                reference
            } else {
                format!("{reference}{CREATE_ONLY}")
            }
        })
        .collect()
}

/// Whether turning a media tool on must stop here: `--models` sets the scope for this run, so
/// its tag cannot be saved (`tag_media_model` refuses), and a picker would only be refused. With no
/// usable model on disk, that is the stop.
fn needs_saved_tag(pick_failed: bool, scope_from_flag: bool) -> bool {
    pick_failed && scope_from_flag
}

/// The status when a repo's `enableImage` / `enableVideo` wins over the value asked for;
/// `None` when the two agree.
fn repo_keeps(tool: MediaTool, asked: bool, effective: bool) -> Option<String> {
    let kept = match (asked, effective) {
        (true, false) => "off",
        (false, true) => "on",
        _ => return None,
    };
    Some(format!("This repo's settings keep {} {kept}", tool.name()))
}

/// The `Image` or `Video` row's switch: `enableImage` / `enableVideo`. The user's own
/// `disabledTools` loses the tool when it holds it, and is written only then. The merged list
/// (with a repo's entries) is not used: `set` writes the global file, so a repo's list would be
/// copied into it. An empty list is removed, not written.
fn write_media_switch(settings: &mut SettingsManager, tool: MediaTool, enabled: bool) {
    match tool {
        MediaTool::Image => settings.set_enable_image(enabled),
        MediaTool::Video => settings.set_enable_video(enabled),
    }
    let global: Vec<String> = settings
        .global_settings()
        .get("disabledTools")
        .and_then(serde_json::Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !global.iter().any(|n| n == tool.name()) {
        return;
    }
    let kept: Vec<String> = global.into_iter().filter(|n| n != tool.name()).collect();
    if kept.is_empty() {
        settings.clear_disabled_tools();
    } else {
        settings.set_disabled_tools(&kept);
    }
}

/// `a`, `a or b`, `a, b or c`, without repeats.
fn or_list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let mut providers: Vec<&str> = Vec::new();
    for name in names {
        if !providers.contains(&name) {
            providers.push(name);
        }
    }
    match providers.split_last() {
        None => String::new(),
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

/// A `[group]` row of the Tools list: built-in tools that are off until the user wants them.
struct ToolGroup {
    id: &'static str,
    label: &'static str,
    description: &'static str,
    enabled: fn(&SettingsManager) -> bool,
    set: fn(&mut SettingsManager, bool),
}

const TOOL_GROUPS: [ToolGroup; 2] = [
    ToolGroup {
        id: "web",
        label: "Web",
        description: "WebFetch and WebSearch: read web pages and search the web. Each new site asks first.",
        enabled: SettingsManager::enable_web,
        set: SettingsManager::set_enable_web,
    },
    ToolGroup {
        id: "browser",
        label: "Browser",
        description: "The Browser tools (BrowserOpen and seven more): open pages in Chromium, click, type and take screenshots. Needs Chrome or Chromium; the first use downloads a small helper.",
        enabled: SettingsManager::enable_browser,
        set: SettingsManager::set_enable_browser,
    },
];

impl Mode {
    /// `showSettingsSelector`: the `/settings` pane in the editor's slot,
    /// built from the live session.
    pub(super) fn show_settings_selector(&mut self) {
        let session = self.session.clone();
        // Read what is on disk now, so the pane, `/model` and the Image tool agree.
        self.session.settings().reload();
        let models = self.model_rows();
        let config = {
            let settings = self.session.settings();
            // The model each of the `Image` and `Video` rows would use now.
            let saved = settings.scoped_models().unwrap_or_default();
            let available = self.session.get_available_models_with_media();
            let model_of = |tool: MediaTool| {
                let model = tool.pick(&saved, &available).ok()?;
                Some(format!("{}/{}", model.provider, model.id))
            };
            let image_model = model_of(MediaTool::Image);
            let video_model = model_of(MediaTool::Video);
            let disabled: HashSet<String> = settings.disabled_tools().into_iter().collect();
            let all_tools = self.session.get_all_tools();
            // Union so tools disabled at startup (absent from the live
            // registry) still appear and can be re-enabled for next session.
            // `Image` and `Video` are always listed, even when off (their registry entry
            // may be missing), and their value is their own setting (see below).
            let names: Vec<String> = all_tools
                .iter()
                .filter(|t| t.source == ToolSource::Builtin)
                .map(|t| t.name.clone())
                .chain(disabled.iter().cloned())
                .chain([MediaTool::Image, MediaTool::Video].map(|t| t.name().to_string()))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            // Order is the pane's: it sorts its rows by hoocode-ts's tool names.
            let tokens: HashMap<&str, usize> = all_tools
                .iter()
                .map(|t| {
                    (
                        t.name.as_str(),
                        measure_tool_schema_tokens(&t.name, &t.description, &t.parameters),
                    )
                })
                .collect();
            let tools = names
                .into_iter()
                .map(|name| ToolToggleInfo {
                    // A media tool is on when its setting is, never by `disabledTools`.
                    enabled: match MediaTool::of(&name) {
                        Some(tool) => tool.enabled(&settings),
                        None => !disabled.contains(&name),
                    },
                    tokens: tokens.get(name.as_str()).copied(),
                    name,
                })
                .collect();
            let learn = settings.learn_settings();
            SettingsConfig {
                auto_compact: settings.compaction_enabled(),
                tools,
                tool_groups: TOOL_GROUPS
                    .iter()
                    .filter(|group| cfg!(unix) || group.id != "browser")
                    .map(|group| ToolGroupInfo {
                        id: group.id.into(),
                        label: group.label.into(),
                        description: group.description.into(),
                        enabled: (group.enabled)(&settings),
                    })
                    .collect(),
                // Resolved fresh on every open, never downloaded.
                // Extension flags arrive with the extension runner (12.3).
                flags: Vec::new(),
                tool_output_max_bytes: settings.tool_output_max_bytes(),
                tool_output_max_lines: settings.tool_output_max_lines(),
                context_gc: settings.context_gc_enabled(),
                show_images: settings.show_images(),
                image_width_cells: settings.image_width_cells(),
                auto_resize_images: settings.image_auto_resize(),
                block_images: settings.block_images(),
                enable_skill_commands: settings.enable_skill_commands(),
                light: settings.light(),
                plugin_install_scope: settings.plugin_install_scope(),
                enable_plugin_tools: settings.enable_plugin_tools(),
                image_model,
                video_model,
                project_pinned_settings: settings.project_settings().keys().cloned().collect(),
                platform: get_workspace_platforms().unwrap_or_default(),
                steering_mode: self.session.steering_mode(),
                follow_up_mode: self.session.follow_up_mode(),
                transport: transport_name(settings.transport()),
                thinking_level: self.session.thinking_level().as_str().to_string(),
                available_thinking_levels: self
                    .session
                    .get_available_thinking_levels()
                    .iter()
                    .map(|l| l.as_str().to_string())
                    .collect(),
                current_theme: settings.theme().unwrap_or_else(|| "dark".into()),
                // `"auto"` first: it follows the OS appearance (light /
                // dark), resolved before the loader ever sees it.
                available_themes: std::iter::once("auto".to_string())
                    .chain(get_available_themes())
                    .collect(),
                hide_thinking_block: self.hide_thinking_block,
                collapse_changelog: settings.collapse_changelog(),
                enable_install_telemetry: settings.enable_install_telemetry(),
                double_escape_action: settings.double_escape_action(),
                tree_filter_mode: settings.tree_filter_mode(),
                show_hardware_cursor: settings.show_hardware_cursor(),
                editor_border: settings.editor_border(),
                editor_padding_x: settings.editor_padding_x(),
                autocomplete_max_visible: settings.autocomplete_max_visible(),
                quiet_startup: settings.quiet_startup(),
                tips_enabled: settings.tips_enabled(),
                clear_on_shrink: settings.clear_on_shrink(),
                show_terminal_progress: settings.show_terminal_progress(),
                warnings: settings.warnings(),
                voice_silence_ms: resolve_voice_silence_ms(settings.voice_silence_ms()),
                learn,
                // Re-measured on every change so the pane can price a toggle.
                measure_token_surface: Some(Rc::new(move || {
                    let tools = session.agent().with_state(|s| s.tools.clone());
                    measure_prompt_surface(&session.system_prompt(), &tools.0)
                })),
                supports_images: get_capabilities().images.is_some(),
                models,
            }
        };
        self.settings_changes.borrow_mut().clear();
        let sink = self.settings_changes.clone();
        let selector = handle(SettingsSelectorComponent::new(config, move |change| {
            sink.borrow_mut().push(change)
        }));
        let list = selector.borrow().settings_list();
        self.set_picker(
            ActivePicker::Settings(selector.clone()),
            as_component(&selector),
        );
        // The list takes the keys, not the pane.
        self.tui.set_focus(Some(list));
    }

    /// `/theme`: the Theme pane alone. Leaving it closes the pane.
    pub(super) fn show_theme_picker(&mut self) {
        self.show_settings_selector();
        if let Some(ActivePicker::Settings(selector)) = &self.picker {
            selector.borrow_mut().open_only("theme");
        }
    }

    /// Apply what the settings pane asked for.
    pub(super) fn poll_settings_selector(&mut self) {
        let done = matches!(&self.picker, Some(ActivePicker::Settings(s)) if s.borrow().is_done());
        if done {
            self.settings_changes
                .borrow_mut()
                .push(SettingsChange::Cancel);
        }
        let changes = std::mem::take(&mut *self.settings_changes.borrow_mut());
        if changes.is_empty() {
            return;
        }
        for change in changes {
            // A media model picker answers after the pane gave way to it. Any other
            // change is applied only while the pane is still up (an image pick
            // may have closed it earlier in this batch).
            let answer = matches!(
                change,
                SettingsChange::ImageModelPicked(_) | SettingsChange::VideoModelPicked(_)
            );
            let open = matches!(self.picker, Some(ActivePicker::Settings(_)));
            if open || answer {
                self.apply_settings_change(change);
            }
        }
        // The pane priced the change before it was applied.
        if let Some(ActivePicker::Settings(selector)) = &self.picker {
            selector.borrow().refresh_token_surface();
        }
    }

    /// Gives the editor back if the settings pane is the picker up.
    fn close_settings_selector(&mut self) {
        if matches!(self.picker, Some(ActivePicker::Settings(_))) {
            self.picker = None;
        }
    }

    /// `SettingsCallbacks`, one change at a time.
    fn apply_settings_change(&mut self, change: SettingsChange) {
        self.dirty.set(true);
        match change {
            SettingsChange::Cancel => {
                self.close_settings_selector();
                self.restore_editor();
            }
            SettingsChange::AutoCompact(enabled) => {
                self.session.set_auto_compaction_enabled(enabled);
            }
            // The `Image` and `Video` rows are their own switches, with their model pickers.
            SettingsChange::ToolEnabled { name, enabled } if MediaTool::of(&name).is_some() => {
                if let Some(tool) = MediaTool::of(&name) {
                    self.toggle_media_tool(tool, enabled);
                }
            }
            SettingsChange::ToolEnabled { name, enabled } => {
                // Persisted for future sessions (the startup denylist).
                let mut disabled: Vec<String> = self.session.settings().disabled_tools();
                disabled.retain(|n| *n != name);
                if !enabled {
                    disabled.push(name.clone());
                }
                self.session.settings().set_disabled_tools(&disabled);
                // Live for this session; a tool removed before launch comes
                // back next session.
                let mut active = self.session.get_active_tool_names();
                active.retain(|n| *n != name);
                if enabled && self.session.get_tool_definition(&name).is_some() {
                    active.push(name);
                }
                self.session.set_active_tools_by_name(&active);
                self.footer_data.set_subagent_enabled(
                    self.session
                        .get_active_tool_names()
                        .iter()
                        .any(|t| t == "Agent"),
                );
            }
            SettingsChange::ImageModelPicked(choice) => {
                self.finish_media_pick(MediaTool::Image, choice)
            }
            SettingsChange::VideoModelPicked(choice) => {
                self.finish_media_pick(MediaTool::Video, choice)
            }
            SettingsChange::ToolGroup { id, enabled } => {
                if let Some(group) = TOOL_GROUPS.iter().find(|g| g.id == id) {
                    (group.set)(&mut self.session.settings(), enabled);
                    // The tools join or leave now, as after a plugin change.
                    self.session.refresh_plugins();
                    self.show_session_plugin_notices();
                }
            }
            SettingsChange::ToolOutputMaxBytes(bytes) => self
                .session
                .settings()
                .set_tool_output_max_bytes(bytes as i64),
            SettingsChange::ToolOutputMaxLines(lines) => self
                .session
                .settings()
                .set_tool_output_max_lines(lines as i64),
            SettingsChange::ContextGc(enabled) => {
                self.session.settings().set_context_gc_enabled(enabled)
            }
            SettingsChange::Flag { name, value } => {
                // Applied live with the extension runner (12.3).
                self.session.settings().set_flag_override(&name, value);
            }
            SettingsChange::ShowImages(enabled) => {
                self.session.settings().set_show_images(enabled);
                self.show_images = enabled;
                for block in self.tool_blocks() {
                    block.borrow_mut().set_show_images(enabled);
                }
            }
            SettingsChange::ImageWidthCells(width) => {
                self.session.settings().set_image_width_cells(width as i64);
                self.image_width_cells = width as u32;
                for block in self.tool_blocks() {
                    block.borrow_mut().set_image_width_cells(width as u32);
                }
            }
            SettingsChange::AutoResizeImages(enabled) => {
                self.session.settings().set_image_auto_resize(enabled)
            }
            SettingsChange::BlockImages(blocked) => {
                self.session.settings().set_block_images(blocked)
            }
            SettingsChange::EnableSkillCommands(enabled) => {
                self.session.settings().set_enable_skill_commands(enabled);
                self.setup_autocomplete_provider();
            }
            SettingsChange::Light(enabled) => self.session.settings().set_light(enabled),
            SettingsChange::PluginInstallScope(scope) => {
                self.session.settings().set_plugin_install_scope(scope)
            }
            SettingsChange::EnablePluginTools(enabled) => {
                self.session.settings().set_enable_plugin_tools(enabled)
            }
            SettingsChange::Platform(platforms) => {
                let tokens: Vec<String> =
                    platforms.iter().map(|p| p.as_str().to_string()).collect();
                self.session.settings().set_platform(Some(&tokens));
                set_platforms(Some(&platforms));
            }
            SettingsChange::SteeringMode(mode) => self.session.set_steering_mode(mode),
            SettingsChange::FollowUpMode(mode) => self.session.set_follow_up_mode(mode),
            SettingsChange::Transport(name) => {
                if let Ok(transport) =
                    serde_json::from_value::<Transport>(serde_json::Value::String(name))
                {
                    self.session.settings().set_transport(transport);
                    self.session.agent().set_transport(Some(transport));
                }
            }
            SettingsChange::ThinkingLevel(level) => {
                if let Some(level) = parse_thinking_level(&level) {
                    self.session.set_thinking_level(level);
                }
            }
            SettingsChange::Theme(name) => {
                // Saved only when it loads: a bad choice never becomes the setting.
                match set_theme(&name, true) {
                    Ok(()) => self.session.settings().set_theme(&name),
                    Err(error) => self.show_error(&format!(
                        "Theme \"{name}\" did not load: {error}. Kept the current theme."
                    )),
                }
                self.tui.invalidate();
            }
            SettingsChange::ThemePreview(name) => {
                if set_theme(&name, true).is_ok() {
                    self.tui.invalidate();
                }
            }
            SettingsChange::HideThinkingBlock(hidden) => {
                self.hide_thinking_block = hidden;
                self.session.settings().set_hide_thinking_block(hidden);
                // `rebuildChatFromMessages`: the transcript again, with the
                // new thinking display.
                self.reset_transcript_view();
                let messages = self.session.messages();
                self.render_session_context(&messages, false);
            }
            SettingsChange::CollapseChangelog(collapsed) => {
                self.session.settings().set_collapse_changelog(collapsed)
            }
            SettingsChange::EnableInstallTelemetry(enabled) => self
                .session
                .settings()
                .set_enable_install_telemetry(enabled),
            SettingsChange::QuietStartup(enabled) => {
                self.session.settings().set_quiet_startup(enabled)
            }
            SettingsChange::TipsEnabled(enabled) => {
                self.session.settings().set_tips_enabled(enabled)
            }
            SettingsChange::DoubleEscapeAction(action) => {
                self.session.settings().set_double_escape_action(action)
            }
            SettingsChange::TreeFilterMode(mode) => {
                self.session.settings().set_tree_filter_mode(mode)
            }
            SettingsChange::ShowHardwareCursor(enabled) => {
                self.session.settings().set_show_hardware_cursor(enabled);
                self.tui.set_show_hardware_cursor(enabled);
            }
            SettingsChange::EditorBorder(border) => {
                self.session.settings().set_editor_border(border);
                let style = match border {
                    EditorBorder::Box => FrameBorderStyle::Box,
                    EditorBorder::Rule => FrameBorderStyle::Rule,
                };
                set_input_frame_border(style);
            }
            SettingsChange::EditorPaddingX(padding) => {
                self.session.settings().set_editor_padding_x(padding as i64);
                self.editor
                    .borrow_mut()
                    .editor
                    .set_padding_x(padding as usize);
            }
            SettingsChange::AutocompleteMaxVisible(max_visible) => {
                self.session
                    .settings()
                    .set_autocomplete_max_visible(max_visible as i64);
                self.editor
                    .borrow_mut()
                    .editor
                    .set_autocomplete_max_visible(max_visible as usize);
            }
            SettingsChange::ClearOnShrink(enabled) => {
                self.session.settings().set_clear_on_shrink(enabled);
                self.tui.set_clear_on_shrink(enabled);
            }
            SettingsChange::ShowTerminalProgress(enabled) => {
                self.session.settings().set_show_terminal_progress(enabled)
            }
            SettingsChange::Warnings(warnings) => self.session.settings().set_warnings(warnings),
            SettingsChange::VoiceSilenceMs(ms) => {
                // Voice input is not ported; the value is kept for it.
                self.session.settings().set_voice_silence_ms(ms as i64)
            }
            SettingsChange::LearnSetting(key, value) => {
                self.session.settings().set_learn_setting(key, value as i64)
            }
            SettingsChange::OpenModels(work) => {
                // The pane gives way to the Models pane.
                self.close_settings_selector();
                self.restore_editor();
                self.show_models_pane(work);
            }
        }
    }

    /// The `Image` or `Video` row turned on or off. Off: its setting off. On: a saved model
    /// turns it on live; with none, a picker of the verified models asks for one.
    fn toggle_media_tool(&mut self, tool: MediaTool, enabled: bool) {
        if !enabled {
            self.set_media_tool(tool, false);
            return;
        }
        // The tag is read from the settings saved for this cwd, as the tool reads
        // it, not from the scope in memory (`--models` replaces that one).
        let saved = SettingsManager::create_default(self.session.cwd())
            .scoped_models()
            .unwrap_or_default();
        let available = self.session.get_available_models_with_media();
        let picked = tool.pick(&saved, &available);
        if picked.is_ok() {
            self.set_media_tool(tool, true);
            return;
        }
        // No tag can be saved this run: the tool stays off and the reason shows.
        let scope_from_flag = hoocode_code_subagents::instance::scoped_models_override_active();
        if needs_saved_tag(picked.is_err(), scope_from_flag) {
            self.show_settings_selector();
            self.show_error(MODELS_FLAG_NO_SAVE);
            return;
        }
        // No usable model: the pane gives way to a picker of the
        // verified models the user can use. Esc leaves the tool off.
        self.close_settings_selector();
        let rows = tool.rows(&available);
        if rows.is_empty() {
            self.show_settings_selector();
            self.show_error(&format!(
                "No login has a verified {} model. Use /login for {}.",
                tool.word(),
                tool.providers()
            ));
            return;
        }
        let sink = self.settings_changes.clone();
        let answer: Answer = Box::new(move |choice| {
            sink.borrow_mut().push(match tool {
                MediaTool::Image => SettingsChange::ImageModelPicked(choice),
                MediaTool::Video => SettingsChange::VideoModelPicked(choice),
            })
        });
        let title = format!("{} model · /settings", tool.name());
        self.show_selector(&title, rows, answer);
    }

    /// Sets the setting and the live tool (see `write_media_switch`). The
    /// merged value applies, so a repo's value wins over the user's: the
    /// live tool and the status follow it. When it differs from `enabled`, an
    /// open pane is rebuilt to show the value that applies.
    pub(super) fn set_media_tool(&mut self, tool: MediaTool, enabled: bool) {
        write_media_switch(&mut self.session.settings(), tool, enabled);
        let effective = tool.enabled(&self.session.settings());
        let registered = self.session.get_tool_definition(tool.name()).is_some();
        let mut active = self.session.get_active_tool_names();
        active.retain(|n| n != tool.name());
        if effective && registered {
            active.push(tool.name().to_string());
        }
        // No settings lock is held here: `set_active_tools_by_name` takes it.
        self.session.set_active_tools_by_name(&active);
        if let Some(note) = repo_keeps(tool, enabled, effective) {
            self.show_status(&note);
            if matches!(self.picker, Some(ActivePicker::Settings(_))) {
                self.show_settings_selector();
            }
        } else if effective && !registered {
            self.show_status(&format!("{} is on from the next session", tool.name()));
        }
    }

    /// A media model picker's answer: tag the chosen model, then turn the tool on.
    /// Esc (`None`) saves nothing. The pane reopens at the top either way, so
    /// a pick says what is on in the status line.
    fn finish_media_pick(&mut self, tool: MediaTool, choice: Option<String>) {
        let mut error = None;
        if let Some(choice) = choice {
            let reference = choice
                .strip_suffix(CREATE_ONLY)
                .unwrap_or(&choice)
                .to_string();
            let available = self.session.get_available_models_with_media();
            let model = available
                .iter()
                .find(|m| format!("{}/{}", m.provider, m.id) == reference)
                .cloned();
            match model.map(|m| self.tag_media_model(&m)) {
                Some(Ok(())) => {
                    self.set_media_tool(tool, true);
                    // Said only when it is on now: `set_media_tool` names a repo's pin
                    // and a tool that is on from the next session.
                    if self
                        .session
                        .get_active_tool_names()
                        .iter()
                        .any(|t| t == tool.name())
                    {
                        self.show_status(&format!("{} is on, with {reference}", tool.name()));
                    }
                }
                Some(Err(message)) => {
                    error = Some(format!("{} model not saved: {message}", tool.name()))
                }
                None => error = Some(format!("{reference} is not available now.")),
            }
        }
        self.show_settings_selector();
        if let Some(error) = error {
            self.show_error(&error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(provider: &str, id: &str) -> Model {
        serde_json::from_value(json!({
            "id": id, "name": id, "api": "openai-completions", "provider": provider,
            "baseUrl": "https://example.test", "contextWindow": 1000, "maxTokens": 100,
        }))
        .unwrap()
    }

    #[test]
    fn image_rows_are_the_verified_models_with_a_login_and_mark_create_only() {
        // `openai-codex/gpt-6-luna` can edit; `opencode-go/gpt-6-luna` only creates.
        // `openai/gpt-5` is signed in but not verified; `gpt-5.6-luna` is verified
        // but has no login here.
        let available = vec![
            model("opencode-go", "gpt-6-luna"),
            model("openai-codex", "gpt-6-luna"),
            model("openai", "gpt-5"),
        ];
        assert_eq!(
            image_model_rows(&available),
            vec![
                "openai-codex/gpt-6-luna".to_string(),
                "opencode-go/gpt-6-luna (create only)".to_string(),
            ]
        );
    }

    #[test]
    fn image_rows_are_empty_without_a_login_to_a_verified_model() {
        assert!(image_model_rows(&[model("openai", "gpt-5")]).is_empty());
    }

    #[test]
    fn provider_list_names_the_verified_providers_in_catalog_order() {
        assert_eq!(
            MediaTool::Image.providers(),
            "openai-codex, opencode-go, cloudflare-workers-ai or agnes"
        );
    }

    /// The user file and the repo file under two temp dirs, loaded as the app
    /// loads them. Returns the dirs (kept alive) and the manager.
    fn scoped_settings(
        user: serde_json::Value,
        repo: serde_json::Value,
    ) -> (tempfile::TempDir, tempfile::TempDir, SettingsManager) {
        let agent = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(agent.path().join("settings.json"), user.to_string()).unwrap();
        std::fs::create_dir_all(cwd.path().join(".hoocode")).unwrap();
        std::fs::write(cwd.path().join(".hoocode/settings.json"), repo.to_string()).unwrap();
        let manager = SettingsManager::create(cwd.path(), agent.path());
        (agent, cwd, manager)
    }

    /// The user file as written.
    fn user_file(agent: &tempfile::TempDir) -> serde_json::Value {
        let text = std::fs::read_to_string(agent.path().join("settings.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn the_pin_decides_the_effective_image_value_and_the_note_names_it() {
        // (repo pin, user asks, effective, note)
        let cases = [
            (
                Some(false),
                true,
                false,
                Some("This repo's settings keep Image off"),
            ),
            (
                Some(true),
                false,
                true,
                Some("This repo's settings keep Image on"),
            ),
            (None, true, true, None),
            (None, false, false, None),
        ];
        for (pin, asked, effective, note) in cases {
            let repo = match pin {
                Some(value) => json!({"enableImage": value}),
                None => json!({}),
            };
            let (_agent, _cwd, mut settings) = scoped_settings(json!({}), repo);
            write_media_switch(&mut settings, MediaTool::Image, asked);
            assert_eq!(
                settings.enable_image(),
                effective,
                "pin {pin:?}, asked {asked}"
            );
            assert_eq!(
                repo_keeps(MediaTool::Image, asked, settings.enable_image()).as_deref(),
                note
            );
        }
    }

    #[test]
    fn the_image_switch_does_not_copy_a_repo_list_into_the_user_file() {
        let (agent, _cwd, mut settings) =
            scoped_settings(json!({}), json!({"disabledTools": ["Read"]}));
        write_media_switch(&mut settings, MediaTool::Image, true);
        let user = user_file(&agent);
        assert_eq!(user["enableImage"], json!(true));
        assert!(user.get("disabledTools").is_none(), "{user}");
    }

    #[test]
    fn the_image_switch_takes_image_out_of_the_user_list_and_keeps_the_rest() {
        let (agent, _cwd, mut settings) = scoped_settings(
            json!({"disabledTools": ["Image", "Shell"]}),
            json!({"disabledTools": ["Read"]}),
        );
        write_media_switch(&mut settings, MediaTool::Image, true);
        assert_eq!(user_file(&agent)["disabledTools"], json!(["Shell"]));
    }

    #[test]
    fn the_image_switch_removes_a_user_list_that_only_held_image() {
        let (agent, _cwd, mut settings) =
            scoped_settings(json!({"disabledTools": ["Image"]}), json!({}));
        write_media_switch(&mut settings, MediaTool::Image, true);
        let user = user_file(&agent);
        assert!(user.get("disabledTools").is_none(), "{user}");
    }

    #[test]
    fn the_image_switch_off_adds_nothing_to_disabled_tools() {
        let (agent, _cwd, mut settings) = scoped_settings(
            json!({"enableImage": true}),
            json!({"disabledTools": ["Read"]}),
        );
        write_media_switch(&mut settings, MediaTool::Image, false);
        let user = user_file(&agent);
        assert_eq!(user["enableImage"], json!(false));
        assert!(user.get("disabledTools").is_none(), "{user}");
    }

    #[test]
    fn image_on_stops_at_once_when_the_flag_scope_is_set_and_the_pick_fails() {
        // `--models` and no image model that picks: the tag cannot be saved, so it stops at once,
        // with or without a tag on disk. A picker would only be refused.
        assert!(needs_saved_tag(true, true));
        // A pick that works is read by the tool, so the flag does not stop it.
        assert!(!needs_saved_tag(false, true));
        // Without `--models` the picker can save the tag, so it is not stopped here.
        assert!(!needs_saved_tag(true, false));
        assert!(!needs_saved_tag(false, false));
    }
}
