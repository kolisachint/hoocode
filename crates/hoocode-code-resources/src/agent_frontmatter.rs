//! `core/agent-frontmatter.ts`: agent definitions (Markdown with YAML
//! frontmatter, Claude Code compatible) and the Claude tool-name shim.

use crate::diagnostics::{DiagnosticType, ResourceDiagnostic};
use crate::frontmatter::parse_frontmatter;
use crate::js::js_string;
use hoocode_agent_types::{upgrade_allow_list, ToolSelector, READ_ONLY_SHELL};
use serde_json::Value;

const MAX_NAME_LENGTH: usize = 64;
const MAX_DESCRIPTION_LENGTH: usize = 1024;

/// `AgentSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSource {
    Builtin,
    User,
    Project,
    ClaudeUser,
    ClaudeProject,
}

/// `MODEL_INHERIT`.
pub const MODEL_INHERIT: &str = "inherit";

/// `HOOCODE_TOOL_NAMES`: built-in tools an agent's `tools` list is normalized against.
pub const HOOCODE_TOOL_NAMES: &[&str] = &["Shell", "Edit", "Read", "Write"];

/// `TASK_TOOL_NAME`: the subagent tool's canonical name (`Agent`).
pub const TASK_TOOL_NAME: &str = "Agent";
/// The companion tool: read the status of, wait for, or collect a background run.
pub const TASK_OUTPUT_TOOL_NAME: &str = "AgentOutput";
/// `TODO_WRITE_TOOL_NAME`.
pub const TODO_WRITE_TOOL_NAME: &str = "TodoWrite";

/// `CLAUDE_TOOL_ALIASES`: lower-cased Claude Code tool name -> hoocode tool.
pub const CLAUDE_TOOL_ALIASES: &[(&str, &str)] = &[
    ("read", "Read"),
    ("write", "Write"),
    ("edit", "Edit"),
    ("bash", "Shell"),
    ("shell", "Shell"),
    // hoocode has no search tool of its own: an agent that lists one gets Shell for commands that
    // only read, so it can search and still change nothing.
    ("codesearch", READ_ONLY_SHELL),
    ("grep", READ_ONLY_SHELL),
    ("glob", READ_ONLY_SHELL),
    ("find", READ_ONLY_SHELL),
    ("webfetch", "WebFetch"),
    ("websearch", "WebSearch"),
];

const KNOWN_MODEL_ALIASES: &[&str] = &[
    "sonnet", "opus", "haiku", "inherit", "cheap", "fast", "standard", "capable",
];

/// `AgentDefinition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDefinition {
    pub name: String,
    pub description: String,
    /// `None` = inherit all parent tools.
    pub tools: Option<Vec<String>>,
    pub disallowed_tools: Option<Vec<String>>,
    /// The default model, not a pin: a model the caller asks for (the Agent
    /// tool's `model`) beats it. `inherit` means the caller's model.
    pub model: Option<String>,
    pub prompt: String,
    pub source: AgentSource,
    pub file_path: Option<String>,
    pub max_turns: Option<u64>,
    /// Advisory token budget (`tokenBudget`), overriding the settings and the
    /// per-type default. Never stops the run.
    pub token_budget: Option<u64>,
    pub background: Option<bool>,
    pub delegate: Option<bool>,
    pub delegate_to: Option<Vec<String>>,
    pub fork: Option<bool>,
}

fn is_valid_name_chars(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// JS `string.length` (UTF-16 code units).
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn validate_name(name: &str) -> Vec<String> {
    if name.is_empty() {
        return vec!["name is required".into()];
    }
    let mut errors = Vec::new();
    if js_len(name) > MAX_NAME_LENGTH {
        errors.push(format!(
            "name exceeds {MAX_NAME_LENGTH} characters ({})",
            js_len(name)
        ));
    }
    if !is_valid_name_chars(name) {
        errors.push(
            "name contains invalid characters (must be lowercase a-z, 0-9, hyphens only)".into(),
        );
    }
    if name.starts_with('-') || name.ends_with('-') {
        errors.push("name must not start or end with a hyphen".into());
    }
    if name.contains("--") {
        errors.push("name must not contain consecutive hyphens".into());
    }
    errors
}

fn validate_description(description: &str) -> Vec<String> {
    if description.trim().is_empty() {
        vec!["description is required".into()]
    } else if js_len(description) > MAX_DESCRIPTION_LENGTH {
        vec![format!(
            "description exceeds {MAX_DESCRIPTION_LENGTH} characters ({})",
            js_len(description)
        )]
    } else {
        Vec::new()
    }
}

fn validate_model(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || KNOWN_MODEL_ALIASES.contains(&trimmed)
        || trimmed.starts_with("claude-")
    {
        return Vec::new();
    }
    vec![format!(
        "model \"{trimmed}\" is not a recognized alias (sonnet | opus | haiku | inherit | cheap | fast | standard | capable) or full model ID; the agent may not load correctly"
    )]
}

/// A `tools` / `allowed-tools` value: a comma-separated string or a YAML list.
fn split_tools_value(value: &Value) -> Vec<String> {
    let tokens: Vec<String> = match value {
        Value::Array(items) => items.iter().map(js_string).collect(),
        other => js_string(other).split(',').map(str::to_string).collect(),
    };
    tokens
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// `normalizeTools` for an agent's `tools` and `disallowedTools`: map Claude Code tool names
/// (case-insensitive) onto hoocode tools, deduped. A bare name with no alias is kept as a `Name`
/// selector, not dropped: it may be a plugin or MCP tool's model-facing name (option D). Whether
/// it matches anything is checked when the session starts (`plugins.md`, Naming and identity).
pub fn normalize_tools(
    value: &Value,
    file_path: Option<&str>,
) -> (Vec<String>, Vec<ResourceDiagnostic>) {
    let (tools, diagnostics) = normalize(value, file_path, true);
    (upgrade_allow_list(tools), diagnostics)
}

/// An agent's `disallowedTools`: as [`normalize_tools`], without the search names. hoocode has no
/// search tool to deny, and a read-only Shell entry here would deny the whole Shell.
pub fn normalize_denied_tools(
    value: &Value,
    file_path: Option<&str>,
) -> (Vec<String>, Vec<ResourceDiagnostic>) {
    let (mut tools, diagnostics) = normalize(value, file_path, true);
    tools.retain(|t| t != READ_ONLY_SHELL);
    (tools, diagnostics)
}

/// The skills' `allowed-tools`: as [`normalize_tools`], but a name with no alias is dropped with
/// a warning.
pub fn normalize_skill_tools(
    value: &Value,
    file_path: Option<&str>,
) -> (Vec<String>, Vec<ResourceDiagnostic>) {
    let (tools, diagnostics) = normalize(value, file_path, false);
    (upgrade_allow_list(tools), diagnostics)
}

fn normalize(
    value: &Value,
    file_path: Option<&str>,
    keep_unmapped: bool,
) -> (Vec<String>, Vec<ResourceDiagnostic>) {
    let mut diagnostics = Vec::new();
    if value.is_array() {
        diagnostics.push(ResourceDiagnostic::warning(
            "tools: use a comma-separated string (\"tools: Read, Shell\") instead of a YAML list for Claude Code compatibility",
            file_path,
        ));
    }
    let mut resolved: Vec<String> = Vec::new();
    for raw in split_tools_value(value) {
        // An entry that is neither a name nor a selector (`ext_*`, `plugin:`, `*`) rejects the
        // definition: it could not select anything, so it is not dropped silently.
        if ToolSelector::parse(&raw).is_err() {
            diagnostics.push(ResourceDiagnostic::error(
                format!(
                    "tool \"{raw}\" is not a tool name or a selector (plugin:<p>, plugin:<p>/<Tool>, plugin:*, mcp:<s>, mcp:<s>/<tool>, mcp:*, Shell:read-only); the agent definition is rejected"
                ),
                file_path,
            ));
            continue;
        }
        // A qualified selector (`plugin:<p>`, `mcp:<s>`, ...) has no alias: it is kept as written,
        // so a subagent can be given those tools. Whether any exists is decided when the session
        // starts.
        if raw.contains(':') {
            let raw = if raw.eq_ignore_ascii_case(READ_ONLY_SHELL) {
                READ_ONLY_SHELL.to_owned()
            } else {
                raw
            };
            if !resolved.contains(&raw) {
                resolved.push(raw);
            }
            continue;
        }
        let lower = raw.to_lowercase();
        let Some((_, mapped)) = CLAUDE_TOOL_ALIASES.iter().find(|(k, _)| *k == lower) else {
            if keep_unmapped {
                if !resolved.contains(&raw) {
                    resolved.push(raw);
                }
                continue;
            }
            diagnostics.push(ResourceDiagnostic::warning(
                format!(
                    "tool \"{raw}\" has no hoocode equivalent and was dropped from the allowlist"
                ),
                file_path,
            ));
            continue;
        };
        if !resolved.iter().any(|t| t == mapped) {
            resolved.push(mapped.to_string());
        }
    }
    (resolved, diagnostics)
}

/// `normalizeModel`: trimmed, `None` when empty or not a string.
pub fn normalize_model(value: Option<&Value>) -> Option<String> {
    let trimmed = value?.as_str()?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// `parseAgentDefinition`: `agent` is `None` only when the definition is
/// unusable (bad frontmatter, no description, unusable name).
pub fn parse_agent_definition(
    raw_content: &str,
    source: AgentSource,
    file_path: Option<&str>,
    fallback_name: Option<&str>,
) -> (Option<AgentDefinition>, Vec<ResourceDiagnostic>) {
    let mut diagnostics = Vec::new();
    let (frontmatter, body) = match parse_frontmatter(raw_content) {
        Ok(parsed) => parsed,
        Err(message) => {
            diagnostics.push(ResourceDiagnostic::warning(message, file_path));
            return (None, diagnostics);
        }
    };
    let warn = |diagnostics: &mut Vec<ResourceDiagnostic>, message: String| {
        diagnostics.push(ResourceDiagnostic::warning(message, file_path));
    };

    let fallback = fallback_name.map(str::to_string).unwrap_or_else(|| {
        file_path
            .map(|p| {
                let base = crate::node_path::basename(p);
                base.strip_suffix(".md").map(str::to_string).unwrap_or(base)
            })
            .unwrap_or_default()
    });
    let name = match frontmatter.get("name") {
        None | Some(Value::Null) => fallback,
        Some(v) => js_string(v),
    }
    .trim()
    .to_string();
    for e in validate_name(&name) {
        warn(&mut diagnostics, e);
    }

    let description = frontmatter
        .get("description")
        .and_then(Value::as_str)
        .map(|d| d.trim().to_string())
        .unwrap_or_default();
    for e in validate_description(&description) {
        warn(&mut diagnostics, e);
    }
    if description.is_empty() || !is_valid_name_chars(&name) {
        return (None, diagnostics);
    }

    let tools = frontmatter.get("tools").filter(|v| !v.is_null()).map(|v| {
        let (tools, d) = normalize_tools(v, file_path);
        diagnostics.extend(d);
        tools
    });
    let disallowed_tools = frontmatter
        .get("disallowedTools")
        .filter(|v| !v.is_null())
        .and_then(|v| {
            let (tools, d) = normalize_denied_tools(v, file_path);
            diagnostics.extend(d);
            (!tools.is_empty()).then_some(tools)
        });

    let model = normalize_model(frontmatter.get("model"));
    if let Some(model) = &model {
        for e in validate_model(model) {
            warn(&mut diagnostics, e);
        }
    }

    let max_turns = frontmatter
        .get("maxTurns")
        .and_then(Value::as_f64)
        .filter(|n| n.fract() == 0.0 && *n > 0.0)
        .map(|n| n as u64);

    let token_budget = frontmatter
        .get("tokenBudget")
        .and_then(Value::as_f64)
        .filter(|n| n.fract() == 0.0 && *n > 0.0)
        .map(|n| n as u64);

    let flag = |key: &str, diagnostics: &mut Vec<ResourceDiagnostic>| match frontmatter.get(key) {
        None => None,
        // `false` is a value, not an absence: `background: false` must
        // survive so the agent can opt out of its default (card 9, 4b).
        Some(Value::Bool(b)) => Some(*b),
        Some(other) => {
            diagnostics.push(ResourceDiagnostic::warning(
                format!(
                    "{key} must be a boolean (true or false), got \"{}\" — field ignored",
                    js_string(other)
                ),
                file_path,
            ));
            None
        }
    };
    let background = flag("background", &mut diagnostics);
    let fork = flag("fork", &mut diagnostics);

    let (mut delegate, mut delegate_to) = (None, None);
    match frontmatter.get("delegate") {
        None => {}
        Some(Value::Bool(true)) => delegate = Some(true),
        Some(Value::Bool(false)) => {}
        Some(value @ (Value::String(_) | Value::Array(_))) => {
            let joined = js_string(value);
            let mut names: Vec<String> = Vec::new();
            for n in joined.split(',').map(|s| s.trim().to_lowercase()) {
                if is_valid_name_chars(&n) && !names.contains(&n) {
                    names.push(n);
                }
            }
            if names.is_empty() {
                warn(
                    &mut diagnostics,
                    format!(
                        "delegate list \"{joined}\" contained no valid agent names — field ignored"
                    ),
                );
            } else {
                delegate = Some(true);
                delegate_to = Some(names);
            }
        }
        Some(other) => warn(
            &mut diagnostics,
            format!(
                "delegate must be a boolean or a list of agent names, got \"{}\" — field ignored",
                js_string(other)
            ),
        ),
    }

    let agent = AgentDefinition {
        name,
        description,
        tools,
        disallowed_tools,
        model,
        prompt: body.trim().to_string(),
        source,
        file_path: file_path.map(str::to_string),
        max_turns,
        token_budget,
        background,
        delegate,
        delegate_to,
        fork,
    };
    // A rejected tool entry rejects the definition (its diagnostic says which entry).
    if diagnostics.iter().any(|d| d.kind == DiagnosticType::Error) {
        return (None, diagnostics);
    }
    (Some(agent), diagnostics)
}
