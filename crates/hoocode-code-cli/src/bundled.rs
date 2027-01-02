//! The web and browser tools that ship inside hoocode (`docs/design/plugins.md`, Decisions).
//!
//! Both are off until the user turns them on (`enableWeb`, `enableBrowser`, user settings only).
//! A session gets them through its plugin source (`plugin_live`), so a switch in `/settings`
//! applies from the next turn, as a plugin change does.
//!
//! - Web: `WebFetch` and `WebSearch` are plain built-in tools (`hoocode-code-tool-web`).
//! - Browser: the helper process the hoo-browser plugin runs, as part of this binary. hoocode
//!   starts itself through a link named `hoo-browser`, and [`run_as_helper`] sees that name. The
//!   tools keep the plugin's identity (`hoo-browser`), so permission rules, `plugin:` selectors
//!   and the sharing with subagents work as they did with the plugin.
//!
//! An installed `webtools` or `hoo-browser` plugin gives way to the built-in one that is on, and
//! works as before while it is off.

use std::sync::{Arc, Mutex};

use hoocode_agent_types::{current_tool_name, PermissionGate};
use hoocode_code_plugins::{LoadedPlugin, PluginSet};
use hoocode_code_settings::SettingsManager;
use hoocode_code_tool_api::ToolDefinition;
use hoocode_code_tool_web::{create_web_tool_definitions, SearchConfig, WebToolOptions};

use crate::ext_tools::{loopback_allowed, ToolNetGate};

/// The plugin whose tools the built-in web tools replace.
const WEB_PLUGIN: &str = "webtools";
/// The built-in browser's name, and the plugin it replaces.
const BROWSER_PLUGIN: &str = "hoo-browser";

/// Which built-in tool groups are on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Switches {
    pub(crate) web: bool,
    pub(crate) browser: bool,
}

impl Switches {
    pub(crate) fn of(settings: &SettingsManager) -> Self {
        Self {
            web: settings.enable_web(),
            // The helper listens on a Unix socket.
            browser: cfg!(unix) && settings.enable_browser(),
        }
    }

    /// The plugin generation with the switches mixed in: a change to either builds the
    /// session's tools again.
    pub(crate) fn generation(self, plugins: u64) -> u64 {
        plugins * 4 + u64::from(self.web) * 2 + u64::from(self.browser)
    }
}

/// `installed` as the session uses it: without the plugins a built-in group replaces, and with
/// the built-in browser when it is on. Also the lines to tell the user.
pub(crate) fn effective(installed: &PluginSet, on: Switches) -> (PluginSet, Vec<String>) {
    let mut set = installed.clone();
    let mut notices = Vec::new();
    for (active, name, built_in) in [
        (on.web, WEB_PLUGIN, "web tools"),
        (on.browser, BROWSER_PLUGIN, "browser tools"),
    ] {
        if active && set.plugins.iter().any(|p| p.name == name) {
            set.plugins.retain(|p| p.name != name);
            notices.push(format!(
                "hoocode's own {built_in} are on, so the {name} plugin is not used. Remove it with /plugin, or turn the built-in ones off in /settings."
            ));
        }
    }
    if on.browser {
        match browser_plugin() {
            Ok(plugin) => set.plugins.push(plugin),
            Err(error) => notices.push(format!("The built-in browser is not available: {error}")),
        }
    }
    (set, notices)
}

/// `WebFetch` and `WebSearch` for a session with `gate`. The search settings are read at every
/// call.
pub(crate) fn web_tools(
    gate: Arc<dyn PermissionGate>,
    settings: Arc<Mutex<SettingsManager>>,
) -> Vec<ToolDefinition> {
    create_web_tool_definitions(WebToolOptions {
        gate: Arc::new(move |asked| {
            let net = ToolNetGate::new(gate.clone());
            // The harness asked about this URL before the call started (`WebFetch` is a gated
            // built-in), so its origin is not asked about twice.
            if let Some(url) = asked {
                net.allow(url);
            }
            Arc::new(net)
        }),
        search: Arc::new(move || {
            let settings = settings.lock().unwrap_or_else(|e| e.into_inner());
            SearchConfig::new(settings.web_search_values())
        }),
        allow_loopback: loopback_allowed(),
    })
}

/// The line for a name in a tool list that is a built-in tool now off, or `None` for any other
/// name. `Image` and `Video` also read as off when no login can make one.
pub(crate) fn off_notice(name: &str) -> Option<String> {
    let name = current_tool_name(name);
    let lower = name.to_ascii_lowercase();
    let row = match lower.as_str() {
        "webfetch" | "websearch" => "Web",
        "image" => "Image",
        "video" => "Video",
        _ if lower.starts_with("browser") => "Browser",
        _ => return None,
    };
    Some(format!(
        "tool \"{name}\" in the tool list is off: turn on {row} in /settings (Tools)"
    ))
}

/// The built-in browser as the plugin set describes a helper.
#[cfg(unix)]
fn browser_plugin() -> Result<LoadedPlugin, String> {
    use hoocode_code_plugins::native::{parse_native, NativeContext};
    use hoocode_code_plugins::{PluginFormat, PluginScope};

    let link = helper_link().map_err(|e| e.to_string())?;
    let data_dir = hoocode_code_paths::user_agents_dir()
        .join("plugin-data")
        .join(BROWSER_PLUGIN);
    let tools: serde_json::Value =
        serde_json::from_str(hoocode_code_browser::TOOLS_JSON).map_err(|e| e.to_string())?;
    let manifest = serde_json::json!({
        "native": {"server": BROWSER_PLUGIN, "shared": true, "tools": tools},
    });
    let server = hoocode_code_mcp::ServerDef {
        name: BROWSER_PLUGIN.to_owned(),
        source: hoocode_code_mcp::Source::Plugin {
            id: BROWSER_PLUGIN.to_owned(),
            path: link.clone(),
            marketplace_trusted: true,
        },
        disabled: false,
        transport: hoocode_code_mcp::Transport::Stdio {
            command: link.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: helper_env(&data_dir),
            cwd: None,
        },
    };
    let root = link
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let parsed = parse_native(
        manifest.as_object(),
        &NativeContext {
            plugin: BROWSER_PLUGIN,
            path: &link,
            servers: &[server],
        },
    );
    let Some(native) = parsed.helper else {
        return Err(format!("{:?}", parsed.diagnostics));
    };
    Ok(LoadedPlugin {
        name: BROWSER_PLUGIN.to_owned(),
        description: "The built-in browser".to_owned(),
        version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        format: PluginFormat::AgentPlugins,
        scope: PluginScope::User,
        root,
        marketplace_trusted: true,
        data_dir,
        skill_dirs: Vec::new(),
        extension_wasm: None,
        tool_render: std::collections::BTreeMap::new(),
        native: Some(native),
        mcp_path: None,
        mcp_servers: Vec::new(),
    })
}

#[cfg(not(unix))]
fn browser_plugin() -> Result<LoadedPlugin, String> {
    Err("it needs macOS or Linux".to_owned())
}

/// The helper's environment: its data folder (the plugin's, so a login made with the plugin is
/// still there), and the certificate bundle given as a flag, which a child would not see.
#[cfg(unix)]
fn helper_env(data_dir: &std::path::Path) -> std::collections::BTreeMap<String, String> {
    let mut env = std::collections::BTreeMap::from([(
        "HOO_BROWSER_DATA".to_owned(),
        data_dir.to_string_lossy().into_owned(),
    )]);
    let tls = hoocode_ai_util::tls::TlsSources::from_process();
    if let Some(path) = tls.explicit_ca_path() {
        env.insert("HOOCODE_CA_CERT".to_owned(), path.to_owned());
    }
    if tls.use_system_ca {
        env.insert("HOOCODE_USE_SYSTEM_CA".to_owned(), "1".to_owned());
    }
    env
}

/// A link named `hoo-browser` to this binary. Each binary path has a folder of its own, so two
/// installed hoocodes never change each other's link.
#[cfg(unix)]
fn helper_link() -> std::io::Result<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;

    let exe = std::env::current_exe()?;
    let digest = Sha256::digest(exe.as_os_str().as_bytes());
    let id: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    let dir = hoocode_code_paths::agent_dir()
        .join("cache")
        .join("helpers")
        .join(id);
    let link = dir.join(BROWSER_PLUGIN);
    if std::fs::read_link(&link).is_ok_and(|target| target == exe) {
        return Ok(link);
    }
    std::fs::create_dir_all(&dir)?;
    // Made under another name and moved into place: another hoocode may be doing the same.
    let fresh = dir.join(format!(".{BROWSER_PLUGIN}-{}", std::process::id()));
    match std::fs::remove_file(&fresh) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::os::unix::fs::symlink(&exe, &fresh)?;
    std::fs::rename(&fresh, &link)?;
    Ok(link)
}

/// Runs the browser helper when this process was started as `hoo-browser` (see
/// [`browser_plugin`]) and returns its exit code; `None` in every other start.
pub fn run_as_helper(program: &str, argv: &[String]) -> Option<i32> {
    let name = std::path::Path::new(program).file_name()?;
    if name != BROWSER_PLUGIN {
        return None;
    }
    #[cfg(unix)]
    {
        hoocode_ai_util::tls::configure_global_tls(
            &hoocode_ai_util::tls::TlsSources::from_process(),
        );
        Some(hoocode_code_browser::run(argv))
    }
    #[cfg(not(unix))]
    {
        let _ = argv;
        None
    }
}
