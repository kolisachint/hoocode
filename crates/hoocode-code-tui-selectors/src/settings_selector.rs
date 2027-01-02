//! The `/settings` pane, hoocode `components/settings-selector.ts`.
//!
//! One [`SettingsList`] as the Settings pane:
//! `Settings  /settings  4,140 tokens per turn`, one row per setting, the
//! selected setting's detail beside them (what every turn carries, its
//! description), the filter row and the hint row. The theme submenu draws
//! as the Theme pane (`SelectSubmenu` with [`SubmenuConsole`]): live
//! preview, `enter` keeps, `esc` reverts. The other settings lists (the
//! categories, Warnings, Platform, Tools, Tool output, Flags) draw as
//! sub-panes on the same console (`Interface  /settings  8 settings`).
//! Shared pane chrome in `code-tui-widgets/src/console.rs`; keys, filtering
//! and events unchanged.
//!
//! One [`SettingsList`] in the prompt's frame. The top level is short: the
//! tool rows, then categories whose submenus hold the leaf settings. Every
//! change goes out as one [`SettingsChange`].
//!
//! Adaptations: TypeScript shares one mutable item object between the flat
//! leaf list and the category submenu that shows it, so a value cycled in a
//! submenu is still there when the submenu is reopened. Here the leaves live
//! in one shared table ([`Leaf`]) that each category rebuilds its rows from
//! and writes changes back to. The forty `on*Change` callbacks are one
//! [`SettingsChange`] enum through one callback.

use hoocode_code_tui_keybindings::{key_display_text, key_hint_text, key_pair_hint, SPACE_KEY};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use hoocode_code_paths::{APP_NAME, CONFIG_DIR_NAME};
use hoocode_code_settings::{
    DoubleEscapeAction, EditorBorder, FlagValue, LearnSettingKey, LearnSettings,
    MarketplacePlatform, PluginInstallScope, QueueMode, ThinkingLevelSetting, TreeFilterMode,
    WarningSettings,
};
use hoocode_code_tools::light::PromptSurface;
use hoocode_code_tui_theme::{get_select_list_theme, get_settings_list_theme, style_input, theme};
use hoocode_code_tui_widgets::console::{hints, query_row, Console};
use hoocode_tui_components::{
    Input, SelectItem, SelectList, SettingItem, SettingsList, SettingsListOptions, Spacer,
    SubmenuOutcome, Text,
};
use hoocode_tui_ratatui::{bold, Line, Palette, Span, Style};
use hoocode_tui_render::{Component, ComponentHandle, Container};
use hoocode_tui_util::{slice_by_column, visible_width, wrap_text_with_ansi};

use crate::framed_list::layout;
use crate::models_pane::{RowModel, Work};
use crate::small_selectors::thinking_level_description;

/// Where a submenu reports how it closed (`done(value?)`).
pub type DoneSlot = Rc<RefCell<Option<SubmenuOutcome>>>;

fn done(slot: &DoneSlot, value: Option<String>) {
    *slot.borrow_mut() = Some(match value {
        Some(value) => SubmenuOutcome::Selected(value),
        None => SubmenuOutcome::Cancelled,
    });
}

/// `ToolToggleInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolToggleInfo {
    pub name: String,
    /// Not in the persisted disabled set.
    pub enabled: bool,
    /// What the tool's schema costs per request, on or off. `None` for a tool
    /// disabled before launch, whose schema this session never built.
    pub tokens: Option<usize>,
}

/// `FlagInfo`: an extension-registered flag; its type follows its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagInfo {
    pub name: String,
    pub description: Option<String>,
    pub value: FlagValue,
}

/// `ToolGroupInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolGroupInfo {
    pub id: String,
    pub label: String,
    pub description: String,
    pub enabled: bool,
}

/// `SettingsConfig`: what the pane shows.
pub struct SettingsConfig {
    pub auto_compact: bool,
    pub tools: Vec<ToolToggleInfo>,
    pub tool_groups: Vec<ToolGroupInfo>,
    pub flags: Vec<FlagInfo>,
    pub tool_output_max_bytes: u64,
    pub tool_output_max_lines: u64,
    pub context_gc: bool,
    pub show_images: bool,
    pub image_width_cells: u64,
    pub auto_resize_images: bool,
    pub block_images: bool,
    pub enable_skill_commands: bool,
    pub light: bool,
    pub plugin_install_scope: PluginInstallScope,
    pub enable_plugin_tools: bool,
    /// settings.json keys the project file sets (they win over a pane row).
    pub project_pinned_settings: Vec<String>,
    /// Platform layouts in force (empty = unset).
    pub platform: Vec<MarketplacePlatform>,
    pub steering_mode: QueueMode,
    pub follow_up_mode: QueueMode,
    pub transport: String,
    pub thinking_level: String,
    pub available_thinking_levels: Vec<String>,
    pub current_theme: String,
    pub available_themes: Vec<String>,
    pub hide_thinking_block: bool,
    pub collapse_changelog: bool,
    pub enable_install_telemetry: bool,
    pub double_escape_action: DoubleEscapeAction,
    pub tree_filter_mode: TreeFilterMode,
    pub show_hardware_cursor: bool,
    pub editor_border: EditorBorder,
    pub editor_padding_x: u64,
    pub autocomplete_max_visible: u64,
    pub quiet_startup: bool,
    pub tips_enabled: bool,
    pub clear_on_shrink: bool,
    pub show_terminal_progress: bool,
    pub warnings: WarningSettings,
    pub voice_silence_ms: u64,
    pub learn: LearnSettings,
    /// Re-measure the fixed per-turn surface; `None` without a session.
    pub measure_token_surface: Option<Rc<dyn Fn() -> PromptSurface>>,
    /// Whether the terminal renders inline images (`getCapabilities().images`).
    pub supports_images: bool,
    /// The rows of `/model`: the kinds of work and their models. The "Models"
    /// row counts them; Enter opens `/model`.
    pub models: Vec<(Work, RowModel)>,
    /// The `Image` tool's model: the `provider/id` tagged `image` in
    /// `scopedModels`, or `None` when no model is tagged yet.
    pub image_model: Option<String>,
    /// The `Video` tool's model: the `provider/id` tagged `video` in `scopedModels`.
    pub video_model: Option<String>,
}

impl Default for SettingsConfig {
    fn default() -> Self {
        Self {
            auto_compact: true,
            tools: Vec::new(),
            tool_groups: Vec::new(),
            flags: Vec::new(),
            tool_output_max_bytes: 8192,
            tool_output_max_lines: 200,
            context_gc: true,
            show_images: false,
            image_width_cells: 80,
            auto_resize_images: true,
            block_images: false,
            enable_skill_commands: true,
            light: false,
            plugin_install_scope: PluginInstallScope::User,
            enable_plugin_tools: false,
            project_pinned_settings: Vec::new(),
            platform: Vec::new(),
            steering_mode: QueueMode::All,
            follow_up_mode: QueueMode::All,
            transport: "auto".into(),
            thinking_level: "off".into(),
            available_thinking_levels: vec!["off".into()],
            current_theme: "dark".into(),
            available_themes: vec!["dark".into()],
            hide_thinking_block: false,
            collapse_changelog: false,
            enable_install_telemetry: false,
            double_escape_action: DoubleEscapeAction::Tree,
            tree_filter_mode: TreeFilterMode::Default,
            show_hardware_cursor: false,
            editor_border: EditorBorder::Box,
            editor_padding_x: 1,
            autocomplete_max_visible: 10,
            quiet_startup: false,
            tips_enabled: true,
            clear_on_shrink: false,
            show_terminal_progress: false,
            warnings: WarningSettings::default(),
            voice_silence_ms: 800,
            learn: LearnSettings {
                max_sessions: 20,
                max_age_days: 30,
                min_repeats: 2,
                min_request_repeats: 3,
                max_proposals: 8,
            },
            measure_token_surface: None,
            supports_images: false,
            models: Vec::new(),
            image_model: None,
            video_model: None,
        }
    }
}

/// One change the pane asks the host to make (`SettingsCallbacks`).
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsChange {
    AutoCompact(bool),
    ToolEnabled {
        name: String,
        enabled: bool,
    },
    ToolGroup {
        id: String,
        enabled: bool,
    },
    /// The answer of that picker: the chosen `provider/id` (with ` (create only)`
    /// for a model that cannot edit), or `None` for Esc.
    ImageModelPicked(Option<String>),
    /// The answer of the video model picker (`None`: closed).
    VideoModelPicked(Option<String>),
    ToolOutputMaxBytes(u64),
    ToolOutputMaxLines(u64),
    ContextGc(bool),
    Flag {
        name: String,
        value: FlagValue,
    },
    ShowImages(bool),
    ImageWidthCells(u64),
    AutoResizeImages(bool),
    BlockImages(bool),
    EnableSkillCommands(bool),
    Light(bool),
    PluginInstallScope(PluginInstallScope),
    EnablePluginTools(bool),
    Platform(Vec<MarketplacePlatform>),
    SteeringMode(QueueMode),
    FollowUpMode(QueueMode),
    Transport(String),
    ThinkingLevel(String),
    Theme(String),
    /// A theme to show while the theme list moves (`onThemePreview`); on
    /// cancel, the theme the list opened on.
    ThemePreview(String),
    HideThinkingBlock(bool),
    CollapseChangelog(bool),
    EnableInstallTelemetry(bool),
    DoubleEscapeAction(DoubleEscapeAction),
    TreeFilterMode(TreeFilterMode),
    ShowHardwareCursor(bool),
    EditorBorder(EditorBorder),
    EditorPaddingX(u64),
    AutocompleteMaxVisible(u64),
    QuietStartup(bool),
    TipsEnabled(bool),
    ClearOnShrink(bool),
    ShowTerminalProgress(bool),
    Warnings(WarningSettings),
    VoiceSilenceMs(u64),
    LearnSetting(LearnSettingKey, u64),
    /// The "Models" row was opened: the host closes the pane and shows `/model`
    /// with this row selected.
    OpenModels(Work),
    /// The pane was closed (`onCancel`).
    Cancel,
}

/// Where the pane's changes go.
pub type SettingsCallback = Rc<RefCell<dyn FnMut(SettingsChange)>>;

fn emit(callback: &SettingsCallback, change: SettingsChange) {
    (callback.borrow_mut())(change);
}

/// `LEARN_SETTINGS`: the `/learn` thresholds as rows, with their presets.
const LEARN_SETTINGS: &[(LearnSettingKey, &str, &str, &[u64])] = &[
    (
        LearnSettingKey::MaxSessions,
        "Sessions scanned",
        "How many recent sessions in this directory /learn mines. Raise it on a repo you touch rarely.",
        &[10, 20, 30, 50, 100],
    ),
    (
        LearnSettingKey::MaxAgeDays,
        "Session age limit",
        "Ignore sessions older than this many days. A pattern that stopped is not a rule.",
        &[7, 14, 30, 60, 90, 180],
    ),
    (
        LearnSettingKey::MinRepeats,
        "Directive repeats",
        "Times a directive must recur before it is proposed. The signal/noise dial: raise it for fewer, better-evidenced proposals.",
        &[2, 3, 4, 5],
    ),
    (
        LearnSettingKey::MinRequestRepeats,
        "Workflow repeats",
        "Non-overlapping repeats a tool sequence needs before it is proposed as a skill.",
        &[2, 3, 4, 5, 6],
    ),
    (
        LearnSettingKey::MaxProposals,
        "Max proposals",
        "Cap on each list in the digest. Every proposal costs the model context.",
        &[3, 5, 8, 12, 20],
    ),
];

fn learn_value(learn: &LearnSettings, key: LearnSettingKey) -> u64 {
    match key {
        LearnSettingKey::MaxSessions => learn.max_sessions,
        LearnSettingKey::MaxAgeDays => learn.max_age_days,
        LearnSettingKey::MinRepeats => learn.min_repeats,
        LearnSettingKey::MinRequestRepeats => learn.min_request_repeats,
        LearnSettingKey::MaxProposals => learn.max_proposals,
    }
}

/// Preset list for a numeric row, always containing the value in force
/// (`presetValues`): a hand-set value must not snap away on the first press.
fn preset_values(presets: &[u64], current: u64) -> Vec<String> {
    let mut all = presets.to_vec();
    if !all.contains(&current) {
        all.push(current);
        all.sort_unstable();
    }
    all.iter().map(u64::to_string).collect()
}

fn bool_str(value: bool) -> String {
    if value { "true" } else { "false" }.to_string()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

fn parse_u64(value: &str) -> u64 {
    value.trim().parse().unwrap_or(0)
}

/// A callback taking a row's value.
type ValueFn = Box<dyn FnMut(&str)>;

/// The shared `(id, value)` change handler.
type ChangeHandler = Rc<dyn Fn(&str, &str)>;

/// The shared `(name, on)` handler of an on/off row.
type SwitchHandler = Rc<dyn Fn(&str, bool)>;

/// A submenu builder, shareable between the rows built from one leaf.
type SubmenuBuilder = Rc<dyn Fn(&str, DoneSlot) -> ComponentHandle>;

/// One row as data, so it can be rebuilt into a [`SettingItem`] each time a
/// list shows it.
#[derive(Clone)]
struct Leaf {
    id: String,
    label: String,
    description: Option<String>,
    current_value: String,
    value_suffix: Option<String>,
    keywords: Option<String>,
    values: Option<Vec<String>>,
    submenu: Option<SubmenuBuilder>,
    /// The group it is in, on a row the top level shows only for a search.
    group: Option<String>,
}

impl Leaf {
    fn cycle(
        id: &str,
        label: &str,
        description: impl Into<String>,
        current: String,
        values: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: Some(description.into()),
            current_value: current,
            value_suffix: None,
            keywords: None,
            values: Some(values),
            submenu: None,
            group: None,
        }
    }

    fn toggle(id: &str, label: &str, description: impl Into<String>, current: bool) -> Self {
        Self::cycle(
            id,
            label,
            description,
            bool_str(current),
            strings(&["true", "false"]),
        )
    }

    fn opens(
        id: &str,
        label: &str,
        description: impl Into<String>,
        current: String,
        submenu: SubmenuBuilder,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: Some(description.into()),
            current_value: current,
            value_suffix: None,
            keywords: None,
            values: None,
            submenu: Some(submenu),
            group: None,
        }
    }

    fn suffix(mut self, suffix: Option<String>) -> Self {
        self.value_suffix = suffix;
        self
    }

    /// This row as the top level's search finds it: `Group › Label`.
    fn found_in(&self, group: &str) -> Self {
        Self {
            keywords: Some(self.label.clone()),
            group: Some(group.to_string()),
            ..self.clone()
        }
    }

    fn to_item(&self) -> SettingItem {
        SettingItem {
            id: self.id.clone(),
            label: match &self.group {
                Some(group) => format!("{group} › {}", self.label),
                None => self.label.clone(),
            },
            found_only: self.group.is_some(),
            description: self.description.clone(),
            current_value: self.current_value.clone(),
            value_suffix: self.value_suffix.clone(),
            keywords: self.keywords.clone(),
            values: self.values.clone(),
            submenu: self.submenu.clone().map(|build| {
                Box::new(move |current: &str, slot: DoneSlot| build(current, slot))
                    as Box<dyn Fn(&str, DoneSlot) -> ComponentHandle>
            }),
        }
    }
}

fn new_list(
    items: Vec<SettingItem>,
    max_visible: usize,
    enable_search: bool,
    on_change: impl FnMut(&str, &str) + 'static,
    on_cancel: impl FnMut() + 'static,
) -> Rc<RefCell<SettingsList>> {
    let mut list = SettingsList::new(
        items,
        max_visible,
        get_settings_list_theme(),
        SettingsListOptions { enable_search },
    );
    list.on_change = Some(Box::new(on_change));
    list.on_cancel = Some(Box::new(on_cancel));
    Rc::new(RefCell::new(list))
}

/// A submenu that is one settings list: the warnings, platform, tools,
/// tool-output, flag and category submenus. Public so a
/// caller can reach the list a factory built (`submenu(...).settingsList`).
/// It draws as a sub-pane of the Settings pane, titled `Label · /settings`
/// (the chip `Label`, the dim `/settings`).
pub struct ListSubmenu {
    list: Rc<RefCell<SettingsList>>,
    /// Values to force back after the list handles a key: a change callback
    /// runs while the list is borrowed, so it cannot write to it directly.
    reverts: Rc<RefCell<Vec<(String, String)>>>,
    /// The sub-pane's title, `Label · /settings`.
    name: String,
}

impl ListSubmenu {
    fn new(list: Rc<RefCell<SettingsList>>, label: &str) -> Self {
        Self {
            list,
            reverts: Rc::default(),
            name: format!("{label} · /settings"),
        }
    }

    /// The list inside (`settingsList`).
    pub fn settings_list(&self) -> Rc<RefCell<SettingsList>> {
        self.list.clone()
    }

    fn handle(self) -> ComponentHandle {
        Rc::new(RefCell::new(self))
    }
}

impl Component for ListSubmenu {
    /// The sub-pane: the same pane grammar as the Settings pane (see
    /// [`settings_console`]), with the hints for the selected row. A submenu
    /// open inside the list (Theme, in Interface) draws through itself.
    fn render(&mut self, width: u16) -> Vec<String> {
        if self.list.borrow().has_submenu() {
            return self.list.borrow_mut().render(width);
        }
        let width = width as usize;
        let list = self.list.borrow();
        let mut console =
            settings_console(&list, &self.name, settings_count(list.items().len()), width);
        let opens = list
            .filtered_items()
            .get(list.selected())
            .is_some_and(|item| item.submenu.is_some());
        let movement = key_pair_hint("tui.select.up", "tui.select.down");
        let confirm = key_hint_text("tui.select.confirm");
        let cancel = key_hint_text("tui.select.cancel");
        let hints: Vec<(&str, &str)> = if opens {
            vec![(&movement, "move"), (&confirm, "open"), (&cancel, "back")]
        } else if list.filtered_items().is_empty() {
            // Nothing matches, so there is no row to toggle or change.
            vec![(&movement, "move"), (&cancel, "back")]
        } else {
            vec![
                (&movement, "move"),
                (SPACE_KEY, "toggle"),
                (&confirm, "change"),
                (&cancel, "back"),
            ]
        };
        console.set_hints(&hints, false);
        console.render(width)
    }

    fn handle_input(&mut self, data: &str) {
        self.list.borrow_mut().handle_input(data);
        let reverts: Vec<_> = self.reverts.borrow_mut().drain(..).collect();
        for (id, value) in reverts {
            self.list.borrow_mut().update_value(&id, &value);
        }
    }

    fn invalidate(&mut self) {
        self.list.borrow_mut().invalidate();
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

/// The list a submenu handle holds, when it is a [`ListSubmenu`].
pub fn submenu_list(handle: &ComponentHandle) -> Option<Rc<RefCell<SettingsList>>> {
    let component = handle.borrow();
    component
        .as_any()?
        .downcast_ref::<ListSubmenu>()
        .map(ListSubmenu::settings_list)
}

/// `WarningSettingsSubmenu`.
fn warning_settings_submenu(
    warnings: WarningSettings,
    on_change: impl Fn(WarningSettings) + 'static,
    slot: DoneSlot,
) -> ComponentHandle {
    let items = vec![Leaf::toggle(
        "anthropic-extra-usage",
        "Anthropic extra usage",
        "Warn when Anthropic subscription auth may use paid extra usage",
        warnings.anthropic_extra_usage.unwrap_or(true),
    )
    .to_item()];
    let max = items.len().min(10);
    let mut state = warnings;
    let list = new_list(
        items,
        max,
        false,
        move |id, value| {
            let on = value == "true";
            match id {
                "anthropic-extra-usage" => state.anthropic_extra_usage = Some(on),
                _ => return,
            }
            on_change(state);
        },
        move || done(&slot, None),
    );
    ListSubmenu::new(list, "Warnings").handle()
}

/// `PLATFORM_ROWS`, in pane order.
const PLATFORM_ROWS: &[(MarketplacePlatform, &str, &str)] = &[
    (
        MarketplacePlatform::Claude,
        "claude",
        "Claude Code layout: .claude/ scaffolds, and authored plugins drop into ~/.claude/skills/<id>/. The default when nothing is set.",
    ),
    (
        MarketplacePlatform::Github,
        "github (copilot, gh)",
        "Copilot layout: .github/ scaffolds, and authored plugins are produced under ~/.agents/publish/github/<id>/.",
    ),
    (
        MarketplacePlatform::Agents,
        "agents (native)",
        "Cross-vendor .agents/ layout. Scaffolds only - a plugin belongs to no marketplace in this layout, so plugin authoring ignores it.",
    ),
];

/// The platform row's value: the selection, or the fallback when empty.
fn platform_summary(platforms: &[MarketplacePlatform]) -> String {
    if platforms.is_empty() {
        "default (claude)".to_string()
    } else {
        platforms
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// `PlatformSubmenu`: one on/off row per target, since the setting is a list.
fn platform_submenu(
    platforms: &[MarketplacePlatform],
    on_change: impl Fn(Vec<MarketplacePlatform>) + 'static,
    slot: DoneSlot,
) -> ComponentHandle {
    let selected: Rc<RefCell<HashSet<MarketplacePlatform>>> =
        Rc::new(RefCell::new(platforms.iter().copied().collect()));
    // Pane order, not click order, so the persisted list is stable.
    let ordered = {
        let selected = selected.clone();
        move || -> Vec<MarketplacePlatform> {
            let selected = selected.borrow();
            PLATFORM_ROWS
                .iter()
                .map(|(p, _, _)| *p)
                .filter(|p| selected.contains(p))
                .collect()
        }
    };
    let items: Vec<SettingItem> = PLATFORM_ROWS
        .iter()
        .map(|(platform, label, description)| {
            let on = if selected.borrow().contains(platform) {
                "on"
            } else {
                "off"
            };
            Leaf::cycle(
                platform.as_str(),
                label,
                *description,
                on.into(),
                strings(&["on", "off"]),
            )
            .to_item()
        })
        .collect();
    let max = items.len().min(10);
    let change_ordered = ordered.clone();
    let list = new_list(
        items,
        max,
        false,
        move |id, value| {
            let Some(platform) = MarketplacePlatform::parse(id) else {
                return;
            };
            if value == "on" {
                selected.borrow_mut().insert(platform);
            } else {
                selected.borrow_mut().remove(&platform);
            }
            on_change(change_ordered());
        },
        move || done(&slot, Some(platform_summary(&ordered()))),
    );
    ListSubmenu::new(list, "Platform").handle()
}

const CORE_TOOLS: &[&str] = &["Read", "Shell", "Edit", "Write"];
const GROUP_PREFIX: &str = "group:";

/// The `Models` row's value: how many kinds of work have a model of their own.
fn models_summary(rows: &[(Work, RowModel)]) -> String {
    let own = rows
        .iter()
        .filter(|(work, model)| {
            *work != Work::Main && matches!(model, RowModel::Set { .. } | RowModel::LoggedOut(_))
        })
        .count();
    match own {
        0 => "1 for all work".into(),
        n => format!("{n} chosen"),
    }
}

/// The built-in `Image` tool (`hoocode-code-tool-image`). Its row is `enableImage`.
const IMAGE_TOOL: &str = "Image";

/// The `Image` row's detail: what the tool does, the model it uses or that
/// no login has one, then the project-pinned note (`pinned`, with its lead space).
fn image_row_detail(image_model: Option<&str>, pinned: &str) -> String {
    let model = match image_model {
        Some(model) => format!("Model: {model}. Change it in /model, Pictures."),
        None => "No login can make images yet: use /login to add one.".to_string(),
    };
    format!("Let the model create and edit images. Each image asks first.\n{model}{pinned}")
}

/// The built-in `Video` tool. Its row is `enableVideo`.
const VIDEO_TOOL: &str = "Video";

/// The `Video` row's detail, as [`image_row_detail`].
fn video_row_detail(video_model: Option<&str>, pinned: &str) -> String {
    let model = match video_model {
        Some(model) => format!("Model: {model}. Change it in /model, Video."),
        None => "No login can make videos yet: use /login to add one.".to_string(),
    };
    format!(
        "Let the model create short videos. Each one costs money and asks first.\n{model}{pinned}"
    )
}

/// The name hoocode-ts gives a tool, the key its Tools pane sorts by
/// (`[...].sort()` over the TS names). hoocode renamed the tools, so the rows
/// are ordered by these keys to keep the same order (Shell, Edit, Read, Write
/// for the core four). Mirrors `TOOL_NAMES` in `migration/tui-parity/harness.py`;
/// a tool without a TS name sorts by its own name.
pub fn tool_row_sort_key(name: &str) -> &str {
    match name {
        "Shell" => "bash",
        "Edit" => "edit",
        "Read" => "read",
        "Write" => "write",
        "AskUserQuestion" => "ask_options",
        "Agent" => "Task",
        "AgentOutput" => "TaskOutput",
        other => other,
    }
}

/// The Tools row's value: `N on`, or `N on · M off` when some tool is off.
fn tools_summary(tools: &[ToolToggleInfo]) -> String {
    let on = tools.iter().filter(|t| t.enabled).count();
    let off = tools.len() - on;
    if off > 0 {
        format!("{on} on · {off} off")
    } else {
        format!("{on} on")
    }
}

/// The rows of the Tools pane: the group switches, then a row for each tool.
fn tool_leaves(
    tools: &[ToolToggleInfo],
    groups: &[ToolGroupInfo],
    image_detail: &str,
    video_detail: &str,
) -> Vec<Leaf> {
    let group_items = groups.iter().map(|group| {
        let id = format!("{GROUP_PREFIX}{}", group.id);
        Leaf::cycle(
            &id,
            &format!("[group] {}", group.label),
            format!(
                "{} Applies from the next message, in every session.",
                group.description
            ),
            if group.enabled { "on" } else { "off" }.into(),
            strings(&["on", "off"]),
        )
    });
    // Rows in hoocode-ts's order (see `tool_row_sort_key`), whatever order the caller gave.
    let mut tools: Vec<&ToolToggleInfo> = tools.iter().collect();
    tools.sort_by(|a, b| {
        tool_row_sort_key(&a.name)
            .cmp(tool_row_sort_key(&b.name))
            .then_with(|| a.name.cmp(&b.name))
    });
    let tool_items = tools.into_iter().map(|tool| {
        let description = if tool.name == IMAGE_TOOL {
            image_detail.to_string()
        } else if tool.name == VIDEO_TOOL {
            video_detail.to_string()
        } else if CORE_TOOLS.contains(&tool.name.as_str()) {
            "Core tool. Disabling leaves the agent unable to perform this action in every session."
                .to_string()
        } else {
            "Disable to remove this tool from the agent this session and every future session."
                .to_string()
        };
        Leaf::cycle(
            &tool.name,
            &tool.name,
            description,
            if tool.enabled { "on" } else { "off" }.into(),
            strings(&["on", "off"]),
        )
        .suffix(
            tool.tokens
                .map(|t| format!("{} tok/turn", token_count(t as u64))),
        )
    });
    group_items.chain(tool_items).collect()
}

/// Whether `name` is the last core tool that is on, by `enabled`: it stays on.
fn is_last_core_tool(name: &str, enabled: impl Fn(&str) -> bool) -> bool {
    CORE_TOOLS.contains(&name) && !CORE_TOOLS.iter().any(|n| *n != name && enabled(n))
}

/// `ToolsSubmenu`: group switches first, then one on/off row per tool. The
/// last core tool cannot be turned off. `image_detail` and `video_detail` are the `Image` and
/// `Video` rows' texts.
fn tools_submenu(
    tools: &[ToolToggleInfo],
    groups: &[ToolGroupInfo],
    image_detail: &str,
    video_detail: &str,
    on_change: impl Fn(&str, bool) + 'static,
    on_group_change: impl Fn(&str, bool) + 'static,
    slot: DoneSlot,
) -> ComponentHandle {
    let enabled: Rc<RefCell<HashMap<String, bool>>> = Rc::new(RefCell::new(
        tools.iter().map(|t| (t.name.clone(), t.enabled)).collect(),
    ));
    let items: Vec<SettingItem> = tool_leaves(tools, groups, image_detail, video_detail)
        .iter()
        .map(Leaf::to_item)
        .collect();
    let max = items.len().min(12);
    let reverts: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let pending = reverts.clone();
    let list = new_list(
        items,
        max,
        true,
        move |id, value| {
            let want = value == "on";
            if let Some(group) = id.strip_prefix(GROUP_PREFIX) {
                on_group_change(group, want);
                return;
            }
            let is_on = |n: &str| enabled.borrow().get(n).copied().unwrap_or(false);
            if !want && is_last_core_tool(id, is_on) {
                pending
                    .borrow_mut()
                    .push((id.to_string(), "on".to_string()));
                return;
            }
            enabled.borrow_mut().insert(id.to_string(), want);
            on_change(id, want);
        },
        move || done(&slot, None),
    );
    let mut submenu = ListSubmenu::new(list, "Tools");
    submenu.reverts = reverts;
    submenu.handle()
}

/// `TOOL_OUTPUT_BYTE_PRESETS`.
const TOOL_OUTPUT_BYTE_PRESETS: &[(&str, u64)] = &[
    ("8 KB", 8 * 1024),
    ("16 KB", 16 * 1024),
    ("32 KB", 32 * 1024),
    ("64 KB", 64 * 1024),
    ("128 KB", 128 * 1024),
];

fn bytes_to_label(bytes: u64) -> String {
    match TOOL_OUTPUT_BYTE_PRESETS.iter().find(|(_, b)| *b == bytes) {
        Some((label, _)) => label.to_string(),
        None => format!("{} KB", (bytes as f64 / 1024.0).round() as u64),
    }
}

/// Byte-cap labels, including a hand-set cap that matches no preset.
fn byte_labels(current: u64) -> Vec<String> {
    let mut all: Vec<(String, u64)> = TOOL_OUTPUT_BYTE_PRESETS
        .iter()
        .map(|(l, b)| (l.to_string(), *b))
        .collect();
    if !TOOL_OUTPUT_BYTE_PRESETS.iter().any(|(_, b)| *b == current) {
        all.push((bytes_to_label(current), current));
    }
    all.sort_by_key(|(_, b)| *b);
    all.into_iter().map(|(l, _)| l).collect()
}

/// `ToolSettingsSubmenu`: single-view note and caps.
fn tool_settings_submenu(
    max_bytes: u64,
    max_lines: u64,
    callback: SettingsCallback,
    slot: DoneSlot,
) -> ComponentHandle {
    let items = vec![
        // Single view: the dial is gone. The note keeps the row searchable
        // and says where the caps live (settings.json only).
        Leaf {
            id: "tool-output-note".into(),
            label: "Single view".into(),
            description: Some(
                "One row per tool call; a block opens in place on Enter. The caps below \
                 truncate future tool results; they live in settings.json as \
                 toolOutput.maxBytes and toolOutput.maxLines."
                    .into(),
            ),
            current_value: format!("{} expands", key_display_text("tui.select.confirm")),
            value_suffix: None,
            keywords: None,
            values: None,
            group: None,
            submenu: None,
        }
        .to_item(),
        Leaf::cycle(
            "output-max-bytes",
            "Max bytes",
            "Byte cap on a single read/bash result before truncation. Applies to future tool calls.",
            bytes_to_label(max_bytes),
            byte_labels(max_bytes),
        )
        .to_item(),
        Leaf::cycle(
            "output-max-lines",
            "Max lines",
            "Line cap on a single read/bash result before truncation. Applies to future tool calls.",
            max_lines.to_string(),
            preset_values(&[200, 400, 800, 1600, 3200], max_lines),
        )
        .to_item(),
    ];
    let max = items.len().min(10);
    let list = new_list(
        items,
        max,
        false,
        move |id, value| match id {
            "output-max-bytes" => {
                // A hand-set cap's label is "<n> KB" by construction.
                let bytes = match TOOL_OUTPUT_BYTE_PRESETS.iter().find(|(l, _)| *l == value) {
                    Some((_, b)) => Some(*b),
                    None => value
                        .trim_end_matches("KB")
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .map(|kb| (kb * 1024.0).round() as u64),
                };
                if let Some(bytes) = bytes.filter(|b| *b > 0) {
                    emit(&callback, SettingsChange::ToolOutputMaxBytes(bytes));
                }
            }
            "output-max-lines" => emit(
                &callback,
                SettingsChange::ToolOutputMaxLines(parse_u64(value)),
            ),
            _ => {}
        },
        move || done(&slot, None),
    );
    ListSubmenu::new(list, "Tool output").handle()
}

/// `FlagStringEditSubmenu`: a one-line editor for a string flag, drawn as a
/// sub-pane: the chip `--name · /settings`, the input as the pane's input row
/// (its caret at the real cursor), and the hint row.
struct FlagStringEditSubmenu {
    name: String,
    input: Rc<RefCell<Input>>,
}

impl FlagStringEditSubmenu {
    fn new(flag_name: &str, current: &str, slot: DoneSlot) -> Self {
        let mut input = Input::new();
        style_input(&mut input);
        input.set_value(current);
        let submit_slot = slot.clone();
        input.on_submit = Some(Box::new(move |value: &str| {
            done(&submit_slot, Some(value.to_string()))
        }));
        input.on_escape = Some(Box::new(move || done(&slot, None)));
        Self {
            name: format!("--{flag_name} · /settings"),
            input: Rc::new(RefCell::new(input)),
        }
    }
}

/// The input's text with the caret at its cursor: a `▏` between the text
/// before and after the cursor, windowed to `width` cells so the caret stays
/// in view. A cut edge shows `…`.
fn input_with_caret(input: &Input, width: usize) -> Line<'static> {
    let value = input.get_value();
    let col = visible_width(hoocode_tui_util::text_slice::prefix(
        value,
        input.get_cursor(),
    ));
    let (start, end) = caret_window(visible_width(value), col, width);
    let mut spans = Vec::new();
    if start > 0 {
        spans.push(Span::raw("…".to_string()));
    }
    spans.push(Span::raw(slice_by_column(value, start, col - start, true)));
    spans.push(Span::raw("▏".to_string()));
    spans.push(Span::raw(slice_by_column(value, col, end - col, true)));
    if end < visible_width(value) {
        spans.push(Span::raw("…".to_string()));
    }
    Line::from(spans)
}

/// The columns `[start, end)` of a `total`-cell value that show around the
/// caret at column `col` in `width` cells. The window follows
/// `Input::render`'s scroll: the caret stays near the middle and the window is
/// clamped at both ends. Each cut edge and the caret take one cell.
fn caret_window(total: usize, col: usize, width: usize) -> (usize, usize) {
    if total < width {
        return (0, total);
    }
    let budget = width.saturating_sub(3);
    let half = budget / 2;
    let start = if col < half {
        0
    } else if col + half > total {
        total.saturating_sub(budget)
    } else {
        col - half
    };
    (start, (start + budget).min(total))
}

impl Component for FlagStringEditSubmenu {
    fn render(&mut self, width: u16) -> Vec<String> {
        let input = self.input.borrow();
        let mut console = Console::new(self.name.clone(), String::new());
        console.query = Some(input_with_caret(&input, console.row_width(width as usize)));
        drop(input);
        console.set_hints(
            &[
                (key_hint_text("tui.input.submit").as_str(), "save"),
                (key_hint_text("tui.select.cancel").as_str(), "back"),
            ],
            false,
        );
        console.render(width as usize)
    }

    fn handle_input(&mut self, data: &str) {
        self.input.borrow_mut().handle_input(data);
    }

    fn invalidate(&mut self) {}
}

/// `FlagsSubmenu`: boolean flags toggle, string flags open an editor.
fn flags_submenu(
    flags: &[FlagInfo],
    callback: SettingsCallback,
    slot: DoneSlot,
) -> ComponentHandle {
    let items: Vec<SettingItem> = flags
        .iter()
        .map(|flag| {
            let base = flag
                .description
                .clone()
                .unwrap_or_else(|| "Extension-registered flag.".to_string());
            let description = format!(
                "{base} Persists across sessions; some flags need a restart to fully apply."
            );
            match &flag.value {
                FlagValue::Bool(on) => Leaf::cycle(
                    &flag.name,
                    &flag.name,
                    description,
                    if *on { "on" } else { "off" }.into(),
                    strings(&["on", "off"]),
                ),
                FlagValue::String(value) => {
                    let name = flag.name.clone();
                    Leaf::opens(
                        &flag.name,
                        &flag.name,
                        description,
                        value.clone(),
                        Rc::new(move |current: &str, slot: DoneSlot| {
                            Rc::new(RefCell::new(FlagStringEditSubmenu::new(
                                &name, current, slot,
                            ))) as ComponentHandle
                        }),
                    )
                }
            }
            .to_item()
        })
        .collect();
    let booleans: HashSet<String> = flags
        .iter()
        .filter(|f| matches!(f.value, FlagValue::Bool(_)))
        .map(|f| f.name.clone())
        .collect();
    let max = items.len().min(12);
    let list = new_list(
        items,
        max,
        true,
        move |id, value| {
            let value = if booleans.contains(id) {
                FlagValue::Bool(value == "on")
            } else {
                FlagValue::String(value.to_string())
            };
            emit(
                &callback,
                SettingsChange::Flag {
                    name: id.to_string(),
                    value,
                },
            );
        },
        move || done(&slot, None),
    );
    ListSubmenu::new(list, "Flags").handle()
}

/// `SelectSubmenu`: a titled select list (thinking level, theme). With
/// [`SubmenuConsole`] it draws as a pane instead (today only Theme).
pub struct SelectSubmenu {
    container: Container,
    list: Rc<RefCell<SelectList>>,
    console: Option<SubmenuConsole>,
    /// The value in use when the pane opened (the `in use` row of a pane that
    /// does not preview).
    current: String,
}

/// Pane chrome for a select submenu: the title, the count, an optional
/// top line, the selected item's detail, and the hint row (all literal, so
/// goldens hold everywhere).
#[derive(Clone, Debug)]
pub struct SubmenuConsole {
    pub title: String,
    pub count: String,
    pub top: String,
    pub hint: Vec<(String, String)>,
    /// The detail beside the list for the selected item.
    pub detail: Option<crate::framed_list::DetailFn>,
    /// Moving the cursor applies the item (the Theme pane): the selected row
    /// is the one in use. When false, the row whose value is the current
    /// setting is in use, and the cursor only moves.
    pub previews: bool,
}

/// `1 theme`, `N themes`.
fn themes_count(count: usize) -> String {
    if count == 1 {
        "1 theme".to_string()
    } else {
        format!("{count} themes")
    }
}

/// `1 level`, `N levels`.
fn levels_count(count: usize) -> String {
    if count == 1 {
        "1 level".to_string()
    } else {
        format!("{count} levels")
    }
}

/// The thinking level's detail: the level and its full description. The row
/// is the mark, the level name and `in use`; the description lives here only.
fn thinking_detail(item: &SelectItem) -> Vec<Line<'static>> {
    let pal = Palette::current();
    let mut rows = vec![Line::from(vec![Span::styled(
        item.value.clone(),
        pal.ink(),
    )])];
    if let Some(description) = thinking_level_description(&item.value) {
        rows.push(Line::from(vec![Span::styled(
            description.to_string(),
            pal.dim(),
        )]));
    }
    rows
}

impl SelectSubmenu {
    pub fn new(
        title: &str,
        description: &str,
        options: Vec<SelectItem>,
        current: &str,
        on_select: impl FnMut(&str) + 'static,
        on_cancel: impl FnMut() + 'static,
        on_selection_change: Option<ValueFn>,
    ) -> Self {
        let t = theme();
        let mut container = Container::default();
        container.add_child(Rc::new(RefCell::new(Text::new(
            t.bold(&t.fg("accent", title)),
            0,
            0,
        ))));
        if !description.is_empty() {
            container.add_child(Rc::new(RefCell::new(Text::new(
                t.fg("muted", description),
                0,
                0,
            ))));
        }
        container.add_child(Rc::new(RefCell::new(Spacer::new(1))));
        let current_index = options.iter().position(|o| o.value == current);
        let max = options.len().min(10);
        let mut list = SelectList::new(options, max, get_select_list_theme(), layout(12, 32));
        if let Some(index) = current_index {
            list.set_selected_index(index);
        }
        let mut on_select = on_select;
        list.on_select = Some(Box::new(move |item: &SelectItem| on_select(&item.value)));
        list.on_cancel = Some(Box::new(on_cancel));
        if let Some(mut change) = on_selection_change {
            list.on_selection_change = Some(Box::new(move |item: &SelectItem| change(&item.value)));
        }
        let list = Rc::new(RefCell::new(list));
        container.add_child(list.clone());
        container.add_child(Rc::new(RefCell::new(Spacer::new(1))));
        container.add_child(Rc::new(RefCell::new(Text::new(
            t.fg(
                "dim",
                &format!(
                    "  {} to select · {} to go back",
                    key_display_text("tui.select.confirm"),
                    key_hint_text("tui.select.cancel")
                ),
            ),
            0,
            0,
        ))));
        Self {
            container,
            list,
            console: None,
            current: current.to_string(),
        }
    }

    /// Draw as a pane instead of the framed list (the Theme submenu).
    pub fn with_console(mut self, console: SubmenuConsole) -> Self {
        self.console = Some(console);
        self
    }
}

impl Component for SelectSubmenu {
    /// The framed list, or the console when [`SubmenuConsole`] is set:
    /// the title and count, the rows with `›` on the selection band, and
    /// the hint foot. Keys and events are unchanged (the list still owns
    /// them, so live preview and revert keep working).
    fn render(&mut self, width: u16) -> Vec<String> {
        if let Some(console) = self.console.clone() {
            return self.render_console(width as usize, &console);
        }
        self.container.render(width)
    }

    fn handle_input(&mut self, data: &str) {
        self.list.borrow_mut().handle_input(data);
    }

    fn invalidate(&mut self) {
        self.container.invalidate();
    }
}

impl SelectSubmenu {
    /// One pane over the select list's window, on the row grammar
    /// (`crate::framed_list::picker_row`): the mark carries the state (`●` the theme in
    /// use, `○` the rest) and `in use` is a dim fact, never colour
    /// alone. Moving the cursor previews the theme at once, so the
    /// selection is always the theme in use while the pane is open.
    fn render_console(&self, width: usize, console: &SubmenuConsole) -> Vec<String> {
        let pal = Palette::current();
        let list = self.list.borrow();
        let mut out = Console::new(console.title.clone(), console.count.clone());
        if !console.top.is_empty() {
            out.top = vec![Line::from(vec![Span::styled(
                console.top.clone(),
                pal.dim(),
            )])];
        }
        // The detail is set before the rows: a split narrows the list
        // column, and rows are built to that width.
        if let (Some(detail), Some(item)) = (console.detail, list.get_selected_item()) {
            out.detail = detail(item);
        }
        let row_width = out.row_width(width);
        let (rows, selected) = list.console_window();
        out.rows = rows
            .iter()
            .enumerate()
            .map(|(i, item)| {
                // The in-use row: the cursor's when the pane previews, else
                // the value the setting holds.
                let in_use = if console.previews {
                    Some(i) == selected
                } else {
                    item.value == self.current
                };
                // The description's target and token fact, as the framed
                // pickers split it (`Moderate reasoning` and `~8k tokens`).
                let (target, fact_texts) =
                    crate::framed_list::split_description(item.description.as_deref());
                // `in use` is primary: it never drops on a narrow row.
                let primary = if in_use {
                    vec![("in use".to_string(), pal.dim())]
                } else {
                    Vec::new()
                };
                let facts = fact_texts
                    .into_iter()
                    .map(|fact| (fact, pal.dim()))
                    .collect();
                crate::framed_list::picker_row(
                    in_use,
                    &item.label,
                    &target,
                    primary,
                    facts,
                    row_width,
                    &pal,
                )
            })
            .collect();
        out.selected = selected;
        if let Some(footer) = list.footer() {
            out.bottom = vec![Line::from(vec![Span::styled(
                format!("  {footer}"),
                pal.dim(),
            )])];
        }
        let pairs: Vec<(&str, &str)> = console
            .hint
            .iter()
            .map(|(key, description)| (key.as_str(), description.as_str()))
            .collect();
        out.hint = hints(&pairs);
        out.render(width)
    }
}

/// Token counts grouped and exact (`tokenCount`): the pane compares numbers,
/// and "2.7k" would hide the difference.
fn token_count(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What every turn carries, for the selected setting's detail: the total,
/// the prompt and schema split, and the dearest tools.
fn launch_weight_detail(surface: &PromptSurface) -> Vec<Line<'static>> {
    let pal = Palette::current();
    let fact = |label: &str, value: String| {
        Line::from(vec![
            Span::styled(format!("{label:<10}"), pal.dim()),
            Span::raw(value),
        ])
    };
    let mut rows = vec![
        fact(
            "per turn",
            format!("{} tokens", token_count(surface.total_tokens as u64)),
        ),
        fact(
            "prompt",
            format!(
                "{} tokens",
                token_count(surface.system_prompt_tokens as u64)
            ),
        ),
        fact(
            "tools",
            format!("{} tokens", token_count(surface.tool_schema_tokens as u64)),
        ),
    ];
    let mut tools = surface.tools.clone();
    tools.sort_by_key(|a| std::cmp::Reverse(a.1));
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (name, tokens) in tools.iter().take(5) {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ".to_string(), pal.dim()));
        }
        spans.push(Span::raw(format!("{name} {}", token_count(*tokens as u64))));
    }
    if tools.len() > 5 {
        spans.push(Span::styled(
            format!(" · {} more", tools.len() - 5),
            pal.dim(),
        ));
    }
    if !spans.is_empty() {
        rows.push(Line::from(spans));
    }
    rows
}

fn format_surface_line(surface: &PromptSurface) -> String {
    let n = surface.tools.len();
    let tools = format!("{n} tool{}", if n == 1 { "" } else { "s" });
    format!(
        "  Per-turn surface: {} tokens  {}",
        token_count(surface.total_tokens as u64),
        theme().fg(
            "dim",
            &format!(
                "({} system prompt + {} schemas, {tools})",
                token_count(surface.system_prompt_tokens as u64),
                token_count(surface.tool_schema_tokens as u64)
            )
        )
    )
}

/// Re-price the pane after a change (`refreshTokenSurface`).
#[derive(Clone)]
struct SurfaceLine {
    text: Option<Rc<RefCell<Text>>>,
    measure: Option<Rc<dyn Fn() -> PromptSurface>>,
    /// The last measured surface, for the console's `N tok/turn` count.
    last: Rc<RefCell<Option<PromptSurface>>>,
}

impl SurfaceLine {
    fn refresh(&self) {
        if let Some(measure) = &self.measure {
            let surface = measure();
            *self.last.borrow_mut() = Some(surface.clone());
            if let Some(text) = &self.text {
                text.borrow_mut().set_text(format_surface_line(&surface));
            }
        }
    }

    /// The `N tok/turn` count, empty without a session to measure.
    fn count_text(&self) -> String {
        match self.last.borrow().as_ref() {
            Some(surface) => format!(
                "{} tokens per turn · prompt {} · tools {}",
                token_count(surface.total_tokens as u64),
                token_count(surface.system_prompt_tokens as u64),
                token_count(surface.tool_schema_tokens as u64),
            ),
            None => String::new(),
        }
    }

    /// The count's short form for a narrow title (`4,140 tokens per turn`):
    /// facts drop at 40 columns (spec §3).
    fn short_text(&self) -> String {
        match self.last.borrow().as_ref() {
            Some(surface) => format!(
                "{} tokens per turn",
                token_count(surface.total_tokens as u64)
            ),
            None => String::new(),
        }
    }

    /// The full count while it fits the title, the short form while it
    /// fits, else nothing (facts drop at 40 columns, spec §3).
    fn count_for_width(&self, prefix: usize, width: usize) -> String {
        let full = self.count_text();
        if prefix + visible_width(&full) <= width {
            full
        } else {
            let short = self.short_text();
            if short.is_empty() || prefix + visible_width(&short) <= width {
                short
            } else {
                String::new()
            }
        }
    }
}

/// `SettingsSelectorComponent`: the whole pane as the Settings pane.
pub struct SettingsSelectorComponent {
    surface: SurfaceLine,
    list: Rc<RefCell<SettingsList>>,
    /// The tools as the pane has changed them. The Tools submenu and its row's
    /// `N on · M off` value read this, so a toggle holds when the submenu reopens.
    tools: Rc<RefCell<Vec<ToolToggleInfo>>>,
    /// The tool groups and the rows of the other groups, as the pane has changed
    /// them: a row that a search shows reads its value here.
    groups: Rc<RefCell<Vec<ToolGroupInfo>>>,
    leaves: Rc<RefCell<Vec<Leaf>>>,
    /// Opened on one setting alone (`/theme`): done when that one closes.
    only: bool,
}

impl SettingsSelectorComponent {
    pub fn new(config: SettingsConfig, callback: impl FnMut(SettingsChange) + 'static) -> Self {
        let callback: SettingsCallback = Rc::new(RefCell::new(callback));
        let config = Rc::new(config);
        let follow_up_key = key_display_text("app.message.followUp");
        let current_warnings = Rc::new(RefCell::new(config.warnings));

        let project_pinned: HashSet<String> =
            config.project_pinned_settings.iter().cloned().collect();
        let pinned_note = |key: &str| -> String {
            if project_pinned.contains(key) {
                // `enableImage` is read live, so the repo value already overrides the row.
                let when = if key == "enableImage" || key == "enableVideo" {
                    "at once"
                } else {
                    "from the next session on"
                };
                format!(" This repo's {CONFIG_DIR_NAME}/settings.json sets {key}, which overrides this row {when}.")
            } else {
                String::new()
            }
        };
        let initial_surface = config.measure_token_surface.as_ref().map(|m| m());
        let surface_text = initial_surface
            .as_ref()
            .map(|s| Rc::new(RefCell::new(Text::new(format_surface_line(s), 0, 0))));
        let surface = SurfaceLine {
            text: surface_text.clone(),
            measure: config.measure_token_surface.clone(),
            last: Rc::new(RefCell::new(initial_surface.clone())),
        };
        let image_detail =
            image_row_detail(config.image_model.as_deref(), &pinned_note("enableImage"));
        let video_detail =
            video_row_detail(config.video_model.as_deref(), &pinned_note("enableVideo"));
        // The tools and groups as the pane changes them (see `tools` on the pane).
        let tools_state = Rc::new(RefCell::new(config.tools.clone()));
        let groups_state = Rc::new(RefCell::new(config.tool_groups.clone()));

        // Every leaf, in the order the flat list of the original has them.
        let mut leaves: Vec<Leaf> = Vec::new();
        leaves.push(Leaf::toggle(
            "autocompact",
            "Auto-compact",
            "Automatically compact context when it gets too large",
            config.auto_compact,
        ));
        if config.supports_images {
            leaves.push(Leaf::toggle(
                "show-images",
                "Show images",
                "Render images inline in terminal",
                config.show_images,
            ));
            leaves.push(Leaf::cycle(
                "image-width-cells",
                "Image width",
                "Preferred inline image width in terminal cells",
                config.image_width_cells.to_string(),
                preset_values(&[60, 80, 120], config.image_width_cells),
            ));
        }
        leaves.push(Leaf::toggle(
            "auto-resize-images",
            "Auto-resize images",
            "Resize large images to 2000x2000 max for better model compatibility",
            config.auto_resize_images,
        ));
        leaves.push(Leaf::toggle(
            "block-images",
            "Block images",
            "Keep images in the chat from being sent to the model. An Image tool edit still uploads its source, after you approve it.",
            config.block_images,
        ));
        leaves.push(Leaf::toggle(
            "context-gc",
            "Context GC",
            "Stub superseded read results (files later edited or re-read) out of the outgoing context.",
            config.context_gc,
        ));
        leaves.push(Leaf::toggle(
            "light",
            "Light preset",
            "Low-token preset for small or local models: read/write/edit/bash only with stripped schemas, a terse system prompt, and no subagents/TodoWrite/skills/context files. Applies on the next session.",
            config.light,
        ));
        leaves.push(Leaf::toggle(
            "skill-commands",
            "Skill commands",
            "Register skills as /skill:name commands",
            config.enable_skill_commands,
        ));
        leaves.push(Leaf::toggle(
            "plugin-tools",
            "Plugin system",
            format!(
                "Autonomous plugin system: the lifecycle tools (SearchPlugins, InstallPlugin, ...), ProposePlugin, and the plugin-reuse nudge. Tools arrive on the next session; the nudge follows at once.{}",
                pinned_note("enablePluginTools")
            ),
            config.enable_plugin_tools,
        ));
        leaves.push(Leaf::cycle(
            "plugin-install-scope",
            "Plugin install scope",
            "Where autonomous plugin installs go: user (~/.agents) or project (this repo, shared)",
            config.plugin_install_scope.as_str().into(),
            strings(&["user", "project"]),
        ));
        let current_platforms = Rc::new(RefCell::new(config.platform.clone()));
        {
            let current_platforms = current_platforms.clone();
            let callback = callback.clone();
            leaves.push(Leaf::opens(
                "platform",
                "Platform",
                format!(
                    "Vendor layout(s) {APP_NAME} writes artifacts in: authored plugins and the /new-skill //new-agent //new-command scaffolds.{}",
                    pinned_note("platform")
                ),
                platform_summary(&config.platform),
                Rc::new(move |_current: &str, slot: DoneSlot| {
                    let platforms = current_platforms.borrow().clone();
                    let current_platforms = current_platforms.clone();
                    let callback = callback.clone();
                    platform_submenu(
                        &platforms,
                        move |platforms| {
                            *current_platforms.borrow_mut() = platforms.clone();
                            emit(&callback, SettingsChange::Platform(platforms));
                        },
                        slot,
                    )
                }),
            ));
        }
        leaves.push(Leaf::toggle(
            "show-hardware-cursor",
            "Show hardware cursor",
            "Show the terminal cursor while still positioning it for IME support",
            config.show_hardware_cursor,
        ));
        leaves.push(Leaf::cycle(
            "editor-border",
            "Editor border",
            "Box draws side borders, rule draws horizontal lines only",
            config.editor_border.as_str().into(),
            strings(&["box", "rule"]),
        ));
        leaves.push(Leaf::cycle(
            "editor-padding",
            "Editor padding",
            "Horizontal padding for input editor (0-3)",
            config.editor_padding_x.to_string(),
            strings(&["0", "1", "2", "3"]),
        ));
        leaves.push(Leaf::cycle(
            "autocomplete-max-visible",
            "Autocomplete max items",
            "Max visible items in autocomplete dropdown (3-20)",
            config.autocomplete_max_visible.to_string(),
            preset_values(&[3, 5, 7, 10, 15, 20], config.autocomplete_max_visible),
        ));
        leaves.push(Leaf::toggle(
            "clear-on-shrink",
            "Clear on shrink",
            "Clear empty rows when content shrinks (may cause flicker)",
            config.clear_on_shrink,
        ));
        leaves.push(Leaf::toggle(
            "terminal-progress",
            "Terminal progress",
            "Show OSC 9;4 progress indicators in the terminal tab bar",
            config.show_terminal_progress,
        ));
        leaves.push(Leaf::cycle(
            "voice-silence-ms",
            "Voice silence window",
            "Trailing-silence (ms) before voice capture auto-stops (300-10000). Env: VOICETOOLS_SILENCE_MS.",
            config.voice_silence_ms.to_string(),
            preset_values(
                &[300, 500, 800, 1200, 2000, 3000, 5000, 8000, 10000],
                config.voice_silence_ms,
            ),
        ));
        for (key, label, description, presets) in LEARN_SETTINGS {
            let value = learn_value(&config.learn, *key);
            leaves.push(Leaf::cycle(
                key.as_str(),
                label,
                *description,
                value.to_string(),
                preset_values(presets, value),
            ));
        }
        // The rows of the original's initial list that the splices above
        // were inserted around.
        leaves.push(Leaf::cycle(
            "steering-mode",
            "Steering mode",
            format!("{} while streaming steers the running agent with that message. 'one-at-a-time': deliver one, wait for response. 'all': deliver all at once.", key_display_text("tui.input.submit")),
            config.steering_mode.as_str().into(),
            strings(&["one-at-a-time", "all"]),
        ));
        leaves.push(Leaf::cycle(
            "follow-up-mode",
            "Follow-up mode",
            format!("{follow_up_key} queues follow-up messages until agent stops. 'one-at-a-time': deliver one, wait for response. 'all': deliver all at once."),
            config.follow_up_mode.as_str().into(),
            strings(&["one-at-a-time", "all"]),
        ));
        leaves.push(Leaf::cycle(
            "transport",
            "Transport",
            "Preferred transport for providers that support multiple transports",
            config.transport.clone(),
            strings(&["sse", "websocket", "websocket-cached", "auto"]),
        ));
        leaves.push(Leaf::toggle(
            "hide-thinking",
            "Hide thinking",
            "Hide thinking blocks in assistant responses",
            config.hide_thinking_block,
        ));
        leaves.push(Leaf::toggle(
            "quiet-startup",
            "Quiet startup",
            "Disable verbose printing at startup",
            config.quiet_startup,
        ));
        leaves.push(Leaf::toggle(
            "tips",
            "Tips",
            "Show an occasional tip on the band above the prompt while idle or streaming. Never interrupts, never repeats until it has run out of things to say.",
            config.tips_enabled,
        ));
        leaves.push(Leaf::toggle(
            "install-telemetry",
            "Install telemetry",
            "Send an anonymous version/update ping after changelog-detected updates",
            config.enable_install_telemetry,
        ));
        leaves.push(Leaf::cycle(
            "double-escape-action",
            "Double-escape action",
            "Action when pressing Escape twice with empty editor",
            config.double_escape_action.as_str().into(),
            strings(&["tree", "fork", "none"]),
        ));
        leaves.push(Leaf::cycle(
            "tree-filter-mode",
            "Tree filter mode",
            "Default filter when opening /tree",
            config.tree_filter_mode.as_str().into(),
            strings(&["default", "no-tools", "user-only", "labeled-only", "all"]),
        ));
        {
            let current_warnings = current_warnings.clone();
            let callback = callback.clone();
            leaves.push(Leaf::opens(
                "warnings",
                "Warnings",
                "Enable or disable individual warnings",
                "configure".into(),
                Rc::new(move |_current: &str, slot: DoneSlot| {
                    let warnings = *current_warnings.borrow();
                    let current_warnings = current_warnings.clone();
                    let callback = callback.clone();
                    warning_settings_submenu(
                        warnings,
                        move |warnings| {
                            *current_warnings.borrow_mut() = warnings;
                            emit(&callback, SettingsChange::Warnings(warnings));
                        },
                        slot,
                    )
                }),
            ));
        }
        {
            let config = config.clone();
            let callback = callback.clone();
            leaves.push(Leaf::opens(
                "thinking",
                "Thinking level",
                "Reasoning depth for thinking-capable models",
                config.thinking_level.clone(),
                Rc::new(move |current: &str, slot: DoneSlot| {
                    let options: Vec<SelectItem> = config
                        .available_thinking_levels
                        .iter()
                        .map(|level| SelectItem {
                            value: level.clone(),
                            label: level.clone(),
                            description: None,
                        })
                        .collect();
                    let callback = callback.clone();
                    let select_slot = slot.clone();
                    let count = levels_count(options.len());
                    let console = SubmenuConsole {
                        title: "Thinking level · /settings".to_string(),
                        count,
                        top: String::new(),
                        hint: vec![
                            (
                                key_pair_hint("tui.select.up", "tui.select.down"),
                                "move".to_string(),
                            ),
                            (key_hint_text("tui.select.confirm"), "set".to_string()),
                            (key_hint_text("tui.select.cancel"), "back".to_string()),
                        ],
                        detail: Some(thinking_detail),
                        previews: false,
                    };
                    Rc::new(RefCell::new(
                        SelectSubmenu::new(
                            "Thinking Level",
                            "Select reasoning depth for thinking-capable models",
                            options,
                            current,
                            move |value| {
                                if ThinkingLevelSetting::parse(value).is_some() {
                                    emit(
                                        &callback,
                                        SettingsChange::ThinkingLevel(value.to_string()),
                                    );
                                }
                                done(&select_slot, Some(value.to_string()));
                            },
                            move || done(&slot, None),
                            None,
                        )
                        .with_console(console),
                    )) as ComponentHandle
                }),
            ));
        }
        {
            let config = config.clone();
            let callback = callback.clone();
            leaves.push(Leaf::opens(
                "theme",
                "Theme",
                "Color theme for the interface",
                config.current_theme.clone(),
                Rc::new(move |current: &str, slot: DoneSlot| {
                    let themes = crate::small_selectors::picker_themes();
                    // A pick is saved to the global settings; this repo's own
                    // `theme` wins over it, so the pane says so.
                    let top = if config.project_pinned_settings.iter().any(|k| k == "theme") {
                        // Short: the pane's left column truncates long rows.
                        "Project sets theme: it wins.".to_string()
                    } else {
                        String::new()
                    };
                    let options = themes
                        .iter()
                        .map(|t| SelectItem {
                            value: t.clone(),
                            label: t.clone(),
                            description: None,
                        })
                        .collect();
                    let select_callback = callback.clone();
                    let cancel_callback = callback.clone();
                    let preview_callback = callback.clone();
                    let select_slot = slot.clone();
                    let original = current.to_string();
                    let hull = SubmenuConsole {
                        title: "Theme · /theme".to_string(),
                        count: themes_count(themes.len()),
                        top,
                        hint: vec![
                            (
                                key_pair_hint("tui.select.up", "tui.select.down"),
                                "preview".to_string(),
                            ),
                            (key_hint_text("tui.select.confirm"), "keep".to_string()),
                            (key_hint_text("tui.select.cancel"), "back".to_string()),
                        ],
                        detail: Some(crate::framed_list::theme_detail),
                        previews: true,
                    };
                    Rc::new(RefCell::new(
                        SelectSubmenu::new(
                            "Theme",
                            "Select color theme",
                            options,
                            current,
                            move |value| {
                                emit(&select_callback, SettingsChange::Theme(value.to_string()));
                                done(&select_slot, Some(value.to_string()));
                            },
                            move || {
                                // Restore the theme the list opened on.
                                emit(
                                    &cancel_callback,
                                    SettingsChange::ThemePreview(original.clone()),
                                );
                                done(&slot, None);
                            },
                            Some(Box::new(move |value: &str| {
                                emit(
                                    &preview_callback,
                                    SettingsChange::ThemePreview(value.to_string()),
                                );
                            })),
                        )
                        .with_console(hull),
                    )) as ComponentHandle
                }),
            ));
        }
        let leaves = Rc::new(RefCell::new(leaves));

        // The tool and flag rows, together near the top.
        let mut top: Vec<Leaf> = Vec::new();
        let set_tool: SwitchHandler = {
            let callback = callback.clone();
            let surface = surface.clone();
            let tools = tools_state.clone();
            Rc::new(move |name: &str, enabled: bool| {
                if let Some(tool) = tools.borrow_mut().iter_mut().find(|t| t.name == name) {
                    tool.enabled = enabled;
                }
                emit(
                    &callback,
                    SettingsChange::ToolEnabled {
                        name: name.to_string(),
                        enabled,
                    },
                );
                // Applied live by the host: the surface is stale.
                surface.refresh();
            })
        };
        let set_group: SwitchHandler = {
            let callback = callback.clone();
            let groups = groups_state.clone();
            Rc::new(move |id: &str, enabled: bool| {
                if let Some(group) = groups.borrow_mut().iter_mut().find(|g| g.id == id) {
                    group.enabled = enabled;
                }
                emit(
                    &callback,
                    SettingsChange::ToolGroup {
                        id: id.to_string(),
                        enabled,
                    },
                )
            })
        };
        // What a search shows besides the top rows: every row of every group.
        let found: RefCell<Vec<Leaf>> = RefCell::new(
            tool_leaves(
                &config.tools,
                &config.tool_groups,
                &image_detail,
                &video_detail,
            )
            .iter()
            .map(|leaf| leaf.found_in("Tools"))
            .collect(),
        );
        {
            let image_detail = image_detail.clone();
            let video_detail = video_detail.clone();
            let tools_state = tools_state.clone();
            let groups_state = groups_state.clone();
            let (set_tool, set_group) = (set_tool.clone(), set_group.clone());
            top.push(
                Leaf::opens(
                    "tools",
                    "Tools",
                    "Enable or disable tools and tool groups (web, browser), each priced by what its schema costs per turn. Changes persist across sessions.",
                    tools_summary(&config.tools),
                    Rc::new(move |_current: &str, slot: DoneSlot| {
                        let (set_tool, set_group) = (set_tool.clone(), set_group.clone());
                        tools_submenu(
                            &tools_state.borrow(),
                            &groups_state.borrow(),
                            &image_detail,
                            &video_detail,
                            move |name, enabled| set_tool(name, enabled),
                            move |id, enabled| set_group(id, enabled),
                            slot,
                        )
                    }),
                )
                .suffix(
                    initial_surface.as_ref().map(|s| {
                        format!("{} tok/turn", token_count(s.tool_schema_tokens as u64))
                    }),
                ),
            );
        }
        {
            let config = config.clone();
            let callback = callback.clone();
            top.push(Leaf::opens(
                "tool-output",
                "Tool output",
                "Blocks open in place; the caps below truncate future tool results.",
                format!(
                    "{} lines · {}",
                    config.tool_output_max_lines,
                    bytes_to_label(config.tool_output_max_bytes)
                ),
                Rc::new(move |_current: &str, slot: DoneSlot| {
                    tool_settings_submenu(
                        config.tool_output_max_bytes,
                        config.tool_output_max_lines,
                        callback.clone(),
                        slot,
                    )
                }),
            ));
        }
        let models_summary = models_summary(&config.models);
        top.push(Leaf::cycle(
            "models",
            "Models",
            format!(
                "One model for each kind of work: the main chat, agents, pictures and video. {} opens /model.{}",
                key_display_text("tui.select.confirm"),
                pinned_note("scopedModels")
            ),
            models_summary.clone(),
            vec![models_summary],
        ));
        if !config.flags.is_empty() {
            let n = config.flags.len();
            let config = config.clone();
            let callback = callback.clone();
            top.push(Leaf::opens(
                "flags",
                "Flags",
                "Set flags registered by extensions. Changes persist across sessions.",
                format!("{n} flag{}", if n == 1 { "" } else { "s" }),
                Rc::new(move |_current: &str, slot: DoneSlot| {
                    flags_submenu(&config.flags, callback.clone(), slot)
                }),
            ));
        }

        // The shared change handler for every leaf (`applyChange`).
        let apply_change: ChangeHandler = {
            let callback = callback.clone();
            let surface = surface.clone();
            Rc::new(move |id: &str, value: &str| {
                let on = value == "true";
                let n = parse_u64(value);
                let change = match id {
                    "autocompact" => Some(SettingsChange::AutoCompact(on)),
                    "show-images" => Some(SettingsChange::ShowImages(on)),
                    "image-width-cells" => Some(SettingsChange::ImageWidthCells(n)),
                    "auto-resize-images" => Some(SettingsChange::AutoResizeImages(on)),
                    "block-images" => Some(SettingsChange::BlockImages(on)),
                    "context-gc" => Some(SettingsChange::ContextGc(on)),
                    "skill-commands" => Some(SettingsChange::EnableSkillCommands(on)),
                    "light" => Some(SettingsChange::Light(on)),
                    "plugin-tools" => Some(SettingsChange::EnablePluginTools(on)),
                    "plugin-install-scope" => {
                        PluginInstallScope::parse(value).map(SettingsChange::PluginInstallScope)
                    }
                    // Display only: each toggle in the submenu applied itself.
                    "platform" => None,
                    "steering-mode" => QueueMode::parse(value).map(SettingsChange::SteeringMode),
                    "follow-up-mode" => QueueMode::parse(value).map(SettingsChange::FollowUpMode),
                    "transport" => Some(SettingsChange::Transport(value.to_string())),
                    "hide-thinking" => Some(SettingsChange::HideThinkingBlock(on)),
                    "collapse-changelog" => Some(SettingsChange::CollapseChangelog(on)),
                    "quiet-startup" => Some(SettingsChange::QuietStartup(on)),
                    "tips" => Some(SettingsChange::TipsEnabled(on)),
                    "install-telemetry" => Some(SettingsChange::EnableInstallTelemetry(on)),
                    "double-escape-action" => {
                        DoubleEscapeAction::parse(value).map(SettingsChange::DoubleEscapeAction)
                    }
                    "tree-filter-mode" => {
                        TreeFilterMode::parse(value).map(SettingsChange::TreeFilterMode)
                    }
                    "show-hardware-cursor" => Some(SettingsChange::ShowHardwareCursor(on)),
                    "editor-border" => EditorBorder::parse(value).map(SettingsChange::EditorBorder),
                    "editor-padding" => Some(SettingsChange::EditorPaddingX(n)),
                    "autocomplete-max-visible" => Some(SettingsChange::AutocompleteMaxVisible(n)),
                    "clear-on-shrink" => Some(SettingsChange::ClearOnShrink(on)),
                    "terminal-progress" => Some(SettingsChange::ShowTerminalProgress(on)),
                    "voice-silence-ms" => Some(SettingsChange::VoiceSilenceMs(n)),
                    // An action row: its single value is the summary, so Enter
                    // "cycles" to it and the host opens the picker.
                    "models" => Some(SettingsChange::OpenModels(Work::Main)),
                    // The /learn rows are keyed by their settings.json name.
                    _ => LearnSettingKey::parse(id).map(|key| SettingsChange::LearnSetting(key, n)),
                };
                if let Some(change) = change {
                    emit(&callback, change);
                }
                // Re-measuring after every change is cheaper than knowing
                // which rows move the surface.
                surface.refresh();
            })
        };

        // A category: a row whose submenu lists some of the leaves.
        let category_row = |id: &str, label: &str, description: &str, ids: Vec<String>| -> Leaf {
            let members: Vec<Leaf> = {
                let leaves = leaves.borrow();
                ids.iter()
                    .filter_map(|id| leaves.iter().find(|l| &l.id == id).cloned())
                    .collect()
            };
            let n = members.len();
            found
                .borrow_mut()
                .extend(members.iter().map(|leaf| leaf.found_in(label)));
            let leaves = leaves.clone();
            let apply_change = apply_change.clone();
            let name = label.to_string();
            Leaf::opens(
                id,
                label,
                description,
                format!("{n} setting{}", if n == 1 { "" } else { "s" }),
                Rc::new(move |_current: &str, slot: DoneSlot| {
                    let items: Vec<SettingItem> = {
                        let leaves = leaves.borrow();
                        ids.iter()
                            .filter_map(|id| leaves.iter().find(|l| &l.id == id))
                            .map(Leaf::to_item)
                            .collect()
                    };
                    let max = items.len().min(10);
                    let leaves = leaves.clone();
                    let apply_change = apply_change.clone();
                    let list = new_list(
                        items,
                        max,
                        true,
                        move |id, value| {
                            // The shared row keeps the value for the next opening.
                            if let Some(leaf) = leaves.borrow_mut().iter_mut().find(|l| l.id == id)
                            {
                                leaf.current_value = value.to_string();
                            }
                            apply_change(id, value);
                        },
                        move || done(&slot, None),
                    );
                    ListSubmenu::new(list, &name).handle()
                }),
            )
        };
        let ids = |ids: &[&str]| -> Vec<String> { strings(ids) };

        top.push(category_row(
            "cat-context",
            "Context",
            "What the model is sent and how much of it: compaction, superseded reads, and the low-token preset.",
            ids(&["autocompact", "context-gc", "light"]),
        ));
        top.push(category_row(
            "cat-behavior",
            "Behavior",
            "Agent and session behavior: steering, follow-up, thinking, escape, tree filter, transport.",
            ids(&[
                "steering-mode",
                "follow-up-mode",
                "thinking",
                "double-escape-action",
                "tree-filter-mode",
                "transport",
            ]),
        ));
        top.push(category_row(
            "cat-interface",
            "Interface",
            "Appearance and editor: theme, thinking visibility, cursor, border, padding, autocomplete, terminal.",
            ids(&[
                "theme",
                "hide-thinking",
                "show-hardware-cursor",
                "editor-border",
                "editor-padding",
                "autocomplete-max-visible",
                "clear-on-shrink",
                "terminal-progress",
            ]),
        ));
        top.push(category_row(
            "cat-plugins",
            "Plugins",
            &format!("The autonomous plugin system's master switch, the vendor layout {APP_NAME} writes, and where autonomous installs land."),
            ids(&["plugin-tools", "platform", "plugin-install-scope"]),
        ));
        top.push(category_row(
            "cat-images",
            "Image display",
            "Show images in the terminal, and resize or block images in the chat.",
            ids(&[
                "show-images",
                "image-width-cells",
                "auto-resize-images",
                "block-images",
            ]),
        ));
        top.push(category_row(
            "cat-learn",
            "Learning",
            "Thresholds /learn mines sessions with: how far back to look, and how often something must repeat.",
            LEARN_SETTINGS.iter().map(|(k, ..)| k.as_str().to_string()).collect(),
        ));
        top.push(category_row(
            "cat-advanced",
            "Advanced",
            "Startup, tips, telemetry, skills, warnings, and voice.",
            ids(&[
                "quiet-startup",
                "tips",
                "install-telemetry",
                "skill-commands",
                "warnings",
                "voice-silence-ms",
            ]),
        ));

        let max = top.len().min(10);
        top.extend(found.into_inner());
        let items: Vec<SettingItem> = top.iter().map(Leaf::to_item).collect();
        let cancel_callback = callback.clone();
        let list = new_list(
            items,
            max,
            true,
            {
                let (tools, leaves) = (tools_state.clone(), leaves.clone());
                move |id, value| {
                    let want = value == "on";
                    if let Some(group) = id.strip_prefix(GROUP_PREFIX) {
                        set_group(group, want);
                    } else if tools.borrow().iter().any(|t| t.name == id) {
                        // A refused change shows nothing: the row's value is read
                        // from the tools each time the pane draws.
                        let is_on =
                            |n: &str| tools.borrow().iter().any(|t| t.name == n && t.enabled);
                        let last = !want && is_last_core_tool(id, is_on);
                        if !last {
                            set_tool(id, want);
                        }
                    } else {
                        // The group's pane shows the value the next time it opens.
                        if let Some(leaf) = leaves.borrow_mut().iter_mut().find(|l| l.id == id) {
                            leaf.current_value = value.to_string();
                        }
                        apply_change(id, value);
                    }
                }
            },
            move || emit(&cancel_callback, SettingsChange::Cancel),
        );

        Self {
            surface,
            list,
            tools: tools_state,
            groups: groups_state,
            leaves,
            only: false,
        }
    }

    /// Re-price the per-turn surface. A host that applies the pane's changes
    /// after the callback returns (rather than inside it) calls this once they
    /// are applied, since the pane's own re-measure ran before them.
    pub fn refresh_token_surface(&self) {
        self.surface.refresh();
    }

    /// Opens one setting's own pane and nothing else (`/theme`).
    pub fn open_only(&mut self, id: &str) {
        self.only = self.list.borrow_mut().open(id);
    }

    /// Whether the one setting it was opened on has closed.
    pub fn is_done(&self) -> bool {
        self.only && !self.list.borrow().has_submenu()
    }

    /// The values of the rows a search shows, as the groups' own panes left them.
    fn sync_found_rows(&self) {
        let mut list = self.list.borrow_mut();
        let on = |enabled: bool| if enabled { "on" } else { "off" };
        for tool in self.tools.borrow().iter() {
            list.update_value(&tool.name, on(tool.enabled));
        }
        for group in self.groups.borrow().iter() {
            list.update_value(&format!("{GROUP_PREFIX}{}", group.id), on(group.enabled));
        }
        for leaf in self.leaves.borrow().iter() {
            list.update_value(&leaf.id, &leaf.current_value);
        }
    }

    /// `getSettingsList()`: the list the keyboard goes to.
    pub fn settings_list(&self) -> Rc<RefCell<SettingsList>> {
        self.list.clone()
    }
}

impl Component for SettingsSelectorComponent {
    /// The Settings pane: one row per setting with ` › ` on the selection
    /// band, the selected setting's detail beside them (below at narrow
    /// widths), the filter row and the hint row. An open submenu renders
    /// through itself: the Theme pane for themes, a sub-pane for the rest.
    /// Keys, filtering and events are unchanged.
    fn render(&mut self, width: u16) -> Vec<String> {
        // The Tools row's value follows the submenu's changes: it is read here,
        // as the submenu closes into this pane.
        let summary = tools_summary(&self.tools.borrow());
        self.list.borrow_mut().update_value("tools", &summary);
        if self.list.borrow().has_submenu() {
            return self.list.borrow_mut().render(width);
        }
        self.sync_found_rows();
        let width = width as usize;
        let list = self.list.borrow();
        let count = if list.query_text().is_empty() {
            // `  Settings  /settings  ` before the count.
            self.surface.count_for_width(23, width)
        } else {
            match list.filtered_items().len() {
                1 => "1 match".to_string(),
                n => format!("{n} matches"),
            }
        };
        let mut console = settings_console(&list, "Settings · /settings", count, width);
        drop(list);
        if !console.detail.is_empty() {
            if let Some(surface) = self.surface.last.borrow().as_ref() {
                console.detail.push(Line::raw(""));
                console.detail.extend(launch_weight_detail(surface));
            }
        }
        console.set_hints(
            &[
                (
                    key_pair_hint("tui.select.up", "tui.select.down").as_str(),
                    "move",
                ),
                (SPACE_KEY, "toggle"),
                (key_hint_text("tui.select.confirm").as_str(), "open"),
                (key_hint_text("tui.select.cancel").as_str(), "close"),
            ],
            false,
        );
        console.render(width)
    }

    fn handle_input(&mut self, data: &str) {
        self.list.borrow_mut().handle_input(data);
    }

    fn invalidate(&mut self) {
        self.list.borrow_mut().invalidate();
    }
}

/// The settings console every settings pane draws: the Settings pane and its
/// sub-panes share it. The chip and count come from `name` and `count`; one
/// row per visible setting (`setting_row`, the selected row's ` › ` comes from
/// the pane); the selected setting's detail beside the rows from 100 columns
/// (`setting_detail`), under them below; the filter row (searchable lists
/// only) and the scroll footer.
/// Hints are the caller's. Keys, filtering and events stay with the list.
fn settings_console(list: &SettingsList, name: &str, count: String, width: usize) -> Console {
    let inner = width.saturating_sub(2);
    let mut console = Console::new(name, count);
    let query = list.query_text().to_string();
    // Only a searchable list has a filter row; the others take no typing.
    if list.search_enabled() {
        console.query = Some(query_row(&query, false));
    }
    let selected = list.selected();
    let window = list.window();
    let items = list.filtered_items();
    // The labels shown, or with no match the whole list's. A row a search found
    // in a group has the group's name before it.
    let longest = |items: &[&SettingItem]| {
        items
            .iter()
            .map(|item| visible_width(&item.label))
            .max()
            .unwrap_or(0)
    };
    let max_label = if items.iter().any(|item| item.found_only) {
        let label = longest(&items).min(inner / 2);
        // The group's name takes room: the list gets the label and a short value.
        console.list_width = Some(label + 16);
        label
    } else {
        longest(&items).min(30)
    };
    console.rows = window
        .clone()
        .filter_map(|i| {
            let item = items.get(i)?;
            Some(setting_row(
                &item.label,
                &item.current_value,
                max_label,
                i == selected,
            ))
        })
        .collect();
    console.selected = window.clone().position(|i| i == selected);
    let pal = Palette::current();
    let mut bottom = Vec::new();
    if items.is_empty() {
        bottom.push(Line::from(vec![Span::styled(
            if query.is_empty() {
                "No settings available".to_string()
            } else {
                "No matching settings".to_string()
            },
            pal.dim(),
        )]));
    } else if let Some(footer) = list.scroll_footer() {
        bottom.push(Line::from(vec![Span::styled(
            format!("  {footer}"),
            pal.dim(),
        )]));
    }
    console.bottom = bottom;
    if let Some(item) = items.get(selected) {
        console.detail = setting_detail(item, inner);
    }
    console
}

/// The count of a settings pane: `1 setting`, `N settings`.
fn settings_count(n: usize) -> String {
    if n == 1 {
        "1 setting".to_string()
    } else {
        format!("{n} settings")
    }
}

/// The selected setting's detail column: its name, the `current` value, the
/// `price` when it has one, then the description wrapped at the detail's
/// width. The Settings pane adds the per-turn surface after it.
fn setting_detail(item: &SettingItem, inner: usize) -> Vec<Line<'static>> {
    let pal = Palette::current();
    // The detail column is about two thirds of the pane when split.
    let wrap_at = (inner * 64 / 100).saturating_sub(3).max(20);
    let mut detail = vec![
        Line::from(vec![Span::raw(item.label.clone())]),
        Line::from(vec![
            Span::styled(format!("{:<10}", "current"), pal.dim()),
            Span::raw(item.current_value.clone()),
        ]),
    ];
    if let Some(suffix) = item
        .value_suffix
        .as_deref()
        .filter(|suffix| !suffix.is_empty())
    {
        detail.push(Line::from(vec![
            Span::styled(format!("{:<10}", "price"), pal.dim()),
            Span::raw(suffix.to_string()),
        ]));
    }
    if let Some(description) = &item.description {
        detail.push(Line::raw(""));
        // A description may run to several paragraphs (`\n`), as the Image row's does.
        for paragraph in description.split('\n') {
            for line in wrap_text_with_ansi(paragraph, wrap_at) {
                detail.push(Line::from(vec![Span::styled(line, pal.dim())]));
            }
        }
    }
    detail
}

/// One setting row (content only; the pane adds the ` › ` marker or
/// gutter and the selection band): the label padded to the pane's column,
/// then the value, dim. A price (`value_suffix`) shows in the detail only.
/// The label is bold on the selected row, as the other panes' selected names are.
fn setting_row(label: &str, value: &str, label_width: usize, selected: bool) -> Line<'static> {
    let pal = Palette::current();
    let padding = " ".repeat(label_width.saturating_sub(visible_width(label)));
    let name = if selected {
        Span::styled(label.to_string(), bold(Style::default()))
    } else {
        Span::raw(label.to_string())
    };
    Line::from(vec![
        name,
        Span::raw(padding),
        Span::raw("  ".to_string()),
        Span::styled(value.to_string(), pal.dim()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_are_grouped() {
        assert_eq!(token_count(0), "0");
        assert_eq!(token_count(849), "849");
        assert_eq!(token_count(2710), "2,710");
        assert_eq!(token_count(1234567), "1,234,567");
    }

    #[test]
    fn a_hand_set_cap_joins_the_byte_presets() {
        assert_eq!(bytes_to_label(8192), "8 KB");
        assert_eq!(bytes_to_label(40 * 1024), "40 KB");
        assert_eq!(
            byte_labels(40 * 1024),
            strings(&["8 KB", "16 KB", "32 KB", "40 KB", "64 KB", "128 KB"])
        );
    }
}
