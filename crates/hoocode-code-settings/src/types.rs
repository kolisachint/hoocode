//! `settings-types.ts` and `settings-defaults.ts`.
//!
//! The on-disk `Settings` stays a raw JSON object (see the crate docs); these
//! are the typed values the manager hands out.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The raw settings object (`Settings`), unknown keys included.
pub type Settings = Map<String, Value>;

macro_rules! str_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        str_enum!($(#[$meta])* $name { $($variant => $text),+ } aliases {});
    };
    // `aliases`: retired spellings `parse` still reads (`as_str` writes only the
    // current one).
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }
        aliases { $($alias:literal => $avariant:ident),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($text => Some($name::$variant),)+
                    $($alias => Some($name::$avariant),)*
                    _ => None,
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

str_enum!(
    /// `steeringMode` / `followUpMode`.
    QueueMode { All => "all", OneAtATime => "one-at-a-time" }
);

str_enum!(
    /// `defaultThinkingLevel`.
    ThinkingLevelSetting {
        Off => "off",
        Minimal => "minimal",
        Low => "low",
        Medium => "medium",
        High => "high",
        XHigh => "xhigh",
        Max => "max",
    }
);

impl From<ThinkingLevelSetting> for hoocode_ai_types::ThinkingLevel {
    fn from(level: ThinkingLevelSetting) -> Self {
        use hoocode_ai_types::ThinkingLevel as T;
        match level {
            ThinkingLevelSetting::Off => T::Off,
            ThinkingLevelSetting::Minimal => T::Minimal,
            ThinkingLevelSetting::Low => T::Low,
            ThinkingLevelSetting::Medium => T::Medium,
            ThinkingLevelSetting::High => T::High,
            ThinkingLevelSetting::XHigh => T::XHigh,
            ThinkingLevelSetting::Max => T::Max,
        }
    }
}

impl From<hoocode_ai_types::ThinkingLevel> for ThinkingLevelSetting {
    fn from(level: hoocode_ai_types::ThinkingLevel) -> Self {
        use hoocode_ai_types::ThinkingLevel as T;
        match level {
            T::Off => Self::Off,
            T::Minimal => Self::Minimal,
            T::Low => Self::Low,
            T::Medium => Self::Medium,
            T::High => Self::High,
            T::XHigh => Self::XHigh,
            T::Max => Self::Max,
        }
    }
}

str_enum!(
    /// `pluginInstallScope`.
    PluginInstallScope { User => "user", Project => "project" }
);

str_enum!(
    /// `doubleEscapeAction`.
    DoubleEscapeAction { Fork => "fork", Tree => "tree", None => "none" }
);

str_enum!(
    /// `treeFilterMode`.
    TreeFilterMode {
        Default => "default",
        NoTools => "no-tools",
        UserOnly => "user-only",
        LabeledOnly => "labeled-only",
        All => "all",
    }
);

str_enum!(
    /// `editorBorder`.
    EditorBorder { Rule => "rule", Box => "box" }
);

str_enum!(
    /// `thinkingDisplay`.
    ThinkingDisplay { Summarized => "summarized", Omitted => "omitted" }
);

str_enum!(
    /// `LearnSettingKey`: the flat `/learn` thresholds.
    LearnSettingKey {
        MaxSessions => "learnMaxSessions",
        MaxAgeDays => "learnMaxAgeDays",
        MinRepeats => "learnMinRepeats",
        MinRequestRepeats => "learnMinRequestRepeats",
        MaxProposals => "learnMaxProposals",
    }
);

str_enum!(
    /// `MarketplacePlatform` (plugins/formats/types.ts): an artifact layout.
    MarketplacePlatform { Agents => "agents", Claude => "claude", Github => "github" }
);

/// `PackageSource`: a package, optionally filtered to some resources.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PackageSource {
    Source(String),
    Filtered(PackageFilter),
}

impl PackageSource {
    pub fn source(&self) -> &str {
        match self {
            Self::Source(source) => source,
            Self::Filtered(filter) => &filter.source,
        }
    }
}

/// The object form of [`PackageSource`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PackageFilter {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Vec<String>>,
    /// Keys this version does not know, kept as written.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `Required<CompactionSettings>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactionSettings {
    pub enabled: bool,
    pub reserve_tokens: u64,
    pub keep_recent_tokens: u64,
    pub max_context_ratio: f64,
}

/// `Required<BranchSummarySettings>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchSummarySettings {
    pub reserve_tokens: u64,
    pub skip_prompt: bool,
}

/// `getRetrySettings()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetrySettings {
    pub enabled: bool,
    pub max_retries: u64,
    pub base_delay_ms: u64,
}

/// `getProviderRetrySettings()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderRetrySettings {
    pub timeout_ms: Option<u64>,
    pub max_retries: Option<u64>,
    pub max_retry_delay_ms: u64,
}

/// `getLearnSettings()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearnSettings {
    pub max_sessions: u64,
    pub max_age_days: u64,
    pub min_repeats: u64,
    pub min_request_repeats: u64,
    pub max_proposals: u64,
}

/// `ModelCategories`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelCategories {
    pub fast: Option<String>,
    pub standard: Option<String>,
    pub capable: Option<String>,
}

/// A tier a scoped model is used for (`scopedModels[].category`), in tier order
/// `cheap` < `fast` < `standard` < `capable` (the derived `Ord`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelCategoryName {
    Cheap,
    Fast,
    Standard,
    Capable,
}

impl ModelCategoryName {
    /// Every tier, lowest first.
    pub const ALL: &'static [ModelCategoryName] = &[
        ModelCategoryName::Cheap,
        ModelCategoryName::Fast,
        ModelCategoryName::Standard,
        ModelCategoryName::Capable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cheap => "cheap",
            Self::Fast => "fast",
            Self::Standard => "standard",
            Self::Capable => "capable",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "cheap" => Some(Self::Cheap),
            "fast" => Some(Self::Fast),
            "standard" => Some(Self::Standard),
            "capable" => Some(Self::Capable),
            _ => None,
        }
    }
}

/// A kind of work that an agent does, for which the person can choose a model.
/// Saved as a `scopedModels[].category`: `cheap` and `fast` are look-ups,
/// `standard` is building, `capable` is hard problems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Job {
    /// Reading and searching.
    LookUp,
    /// Edits, tests, commands.
    Build,
    /// Design, reviews, and what failed twice.
    Hard,
}

impl Job {
    pub const ALL: [Job; 3] = [Job::LookUp, Job::Build, Job::Hard];

    /// The name the Agent tool and an agent's `model:` use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LookUp => "look-up",
            Self::Build => "build",
            Self::Hard => "hard",
        }
    }

    /// A job by its name, or by the category that stood for it before.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "look-up" | "look-ups" | "lookup" | "look up" => Some(Self::LookUp),
            "build" | "building" => Some(Self::Build),
            "hard" | "hard problems" => Some(Self::Hard),
            _ => ModelCategoryName::parse(&value).map(Self::of),
        }
    }

    pub fn of(category: ModelCategoryName) -> Self {
        match category {
            ModelCategoryName::Cheap | ModelCategoryName::Fast => Self::LookUp,
            ModelCategoryName::Standard => Self::Build,
            ModelCategoryName::Capable => Self::Hard,
        }
    }

    /// The category the job is saved as.
    pub fn category(self) -> ModelCategoryName {
        match self {
            Self::LookUp => ModelCategoryName::Fast,
            Self::Build => ModelCategoryName::Standard,
            Self::Hard => ModelCategoryName::Capable,
        }
    }
}

impl std::fmt::Display for ModelCategoryName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One entry of `scopedModels`: a model the user scoped, with its effort and
/// optional category and alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedModel {
    /// `provider/id`, or a glob pattern.
    pub model: String,
    /// A thinking level name (`off` ... `max`), kept as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<ModelCategoryName>,
    /// Short name, unique across the list, `[a-z0-9-]` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Whether the `Image` tool generates with this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageUse>,
    /// Whether the `Video` tool generates with this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoUse>,
}

impl ScopedModel {
    /// Whether the entry is part of the chat scope: cycling, categories, subagent choice. An
    /// `image: only` entry and a video entry are not.
    pub fn is_chat(&self) -> bool {
        self.image != Some(ImageUse::Only) && self.video.is_none()
    }
}

/// The alias `image` is reserved, as the tier names are: it names the image model.
pub const IMAGE_ALIAS: &str = "image";

/// How a scoped model is used for images (`scopedModels[].image`). Not a category: tiers fall
/// back to each other, and a chat request must never land on an image model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageUse {
    /// Scoped for chat as usual, and also used for images.
    Also,
    /// Used for images only: not part of model cycling, categories or subagent choice.
    Only,
}

/// The alias `video` is reserved: it names the video model.
pub const VIDEO_ALIAS: &str = "video";

/// How a scoped model is used for videos (`scopedModels[].video`). A video model does not chat,
/// so there is only `only`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoUse {
    Only,
}

/// `WarningSettings` (`getWarnings` fills the defaults in).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WarningSettings {
    pub anthropic_extra_usage: Option<bool>,
}

/// A persisted extension flag value (`flags`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlagValue {
    Bool(bool),
    String(String),
}

impl FlagValue {
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::Bool(b) => Value::Bool(*b),
            Self::String(s) => Value::String(s.clone()),
        }
    }
}

/// `DEFAULT_SETTINGS` as JSON.
const DEFAULT_SETTINGS_JSON: &str = r#"{
    "transport": "auto",
    "steeringMode": "one-at-a-time",
    "followUpMode": "one-at-a-time",
    "compaction": {
        "enabled": true,
        "reserveTokens": 16384,
        "keepRecentTokens": 20000,
        "maxContextRatio": 0.75
    },
    "toolOutput": {
        "maxBytes": 32768,
        "maxLines": 800
    },
    "contextGc": {
        "enabled": true
    },
    "voice": {
        "silenceMs": 800
    },
    "disabledTools": [],
    "branchSummary": {
        "reserveTokens": 16384,
        "skipPrompt": false
    },
    "retry": {
        "enabled": true,
        "maxRetries": 5,
        "baseDelayMs": 2000,
        "provider": {
            "maxRetryDelayMs": 60000
        }
    },
    "hideThinkingBlock": false,
    "quietStartup": false,
    "collapseChangelog": false,
    "enableInstallTelemetry": true,
    "enableSkillCommands": true,
    "enableSubagent": true,
    "warmSubagents": false,
    "maxSubagentDepth": 4,
    "subagentConcurrency": 12,
    "nestedSubagentConcurrency": 6,
    "subagentMaxTurns": 200,
    "subagentDeadlineMinutes": 60,
    "subagentStallSeconds": 1200,
    "subagentMaxRssMb": 4096,
    "subagentToolStallSeconds": 1800,
    "subagentQueuePerSlot": 8,
    "subagentShellTimeoutSeconds": 1200,
    "subagentWaitTimeoutSeconds": 300,
    "subagentReportMaxTokens": 8000,
    "maxOutputTokens": 64000,
    "enableTodoWrite": true,
    "autoNameSessions": true,
    "enablePluginTools": false,
    "enableImage": true,
    "enableVideo": true,
    "enableWeb": false,
    "enableBrowser": false,
    "enableBackgroundShell": true,
    "pluginInstallScope": "user",
    "deferMcpSchemas": true,
    "checkForUpdates": true,
    "learnMaxSessions": 20,
    "learnMaxAgeDays": 30,
    "learnMinRepeats": 2,
    "learnMinRequestRepeats": 3,
    "learnMaxProposals": 8,
    "light": false,
    "terminal": {
        "showImages": true,
        "imageWidthCells": 60,
        "clearOnShrink": false,
        "showTerminalProgress": false,
        "chimeOnTurnComplete": false
    },
    "images": {
        "autoResize": true,
        "blockImages": false
    },
    "tips": {
        "enabled": true,
        "seen": [],
        "starNudges": 0
    },
    "doubleEscapeAction": "tree",
    "treeFilterMode": "default",
    "editorBorder": "box",
    "editorPaddingX": 1,
    "autocompleteMaxVisible": 5,
    "markdown": {
        "codeBlockIndent": "  "
    },
    "warnings": {
        "anthropicExtraUsage": true
    },
    "packages": [],
    "extensions": [],
    "skills": [],
    "prompts": [],
    "slashCommands": []
}"#;

/// `DEFAULT_SETTINGS`.
pub fn default_settings() -> Settings {
    serde_json::from_str(DEFAULT_SETTINGS_JSON).expect("DEFAULT_SETTINGS is a JSON object")
}
