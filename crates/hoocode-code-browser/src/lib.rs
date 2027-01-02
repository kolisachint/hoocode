//! The built-in browser helper (`docs/design/plugins.md`, Browser): one shared Chromium
//! driven through the agent-browser CLI, one tab lease per agent, MCP Streamable HTTP on a
//! Unix socket.
//!
//! Two modes, both started as `hoo-browser` (a link to the hoocode binary):
//! - Helper: `hoo-browser --parent-pid <pid>` with `HOOCODE_HELPER_SOCKET` and
//!   `HOOCODE_HELPER_TOKEN` in the environment.
//! - CLI fallback: `hoo-browser cli <agent-browser args...>` calls the hidden `browser_cli`
//!   tool on the live helper, scoped to the caller's sessions.
#![cfg(unix)]
// Unit tests: `#[tokio::test]` expands to a runtime builder.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod backend;
pub mod client;
pub mod error;
pub mod exec;
pub mod server;
pub mod state;
pub mod text;

use std::path::{Path, PathBuf};

use crate::error::HooError;

/// The name the helper runs under, and the plugin name its tools carry.
pub const NAME: &str = "hoo-browser";

/// The tools the model sees, as a plugin manifest declares them (name, description, input
/// schema, permission hint).
pub const TOOLS_JSON: &str = include_str!("tools.json");

/// Runs the helper or the CLI fallback and returns the exit code.
pub fn run(argv: &[String]) -> i32 {
    match hoocode_runtime::block_on_entry(run_async(argv)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("hoo-browser: {error}");
            error.exit_code()
        }
    }
}

/// True while the parent process still exists (kill with signal 0 checks).
fn parent_alive(pid: u32) -> bool {
    // SAFETY: kill with signal 0 only checks, it sends nothing.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return true;
    }
    let error = std::io::Error::last_os_error();
    // EPERM: a process exists that we may not signal. Anything else (ESRCH,
    // EINVAL) means it is gone.
    error.raw_os_error() == Some(libc::EPERM)
}

fn env_required(name: &str) -> Result<String, HooError> {
    std::env::var(name).map_err(|_| {
        HooError::Usage(format!(
            "{name} is required (set by the hoocode supervisor)"
        ))
    })
}

/// A setting of the browser from the environment: `HOOCODE_BROWSER_<name>`, else
/// `HOO_BROWSER_<name>`, its name while the browser was a plugin.
pub(crate) fn setting(name: &str) -> Option<String> {
    ["HOOCODE_BROWSER_", "HOO_BROWSER_"]
        .iter()
        .find_map(|prefix| std::env::var(format!("{prefix}{name}")).ok())
}

/// The plugin data dir: `HOO_BROWSER_DATA` (from `mcp.json` env
/// `${PLUGIN_DATA}`), else `PLUGIN_DATA`, else the per-session runtime dir
/// (the helper socket's parent, removed by hoocode at session end). No
/// `/tmp` fallback (M4): a predictable shared dir would leak browsing state
/// across sessions and users.
fn data_dir(runtime: &Path) -> PathBuf {
    for dir in [setting("DATA"), std::env::var("PLUGIN_DATA").ok()] {
        if let Some(dir) = dir.filter(|dir| !dir.is_empty()) {
            return PathBuf::from(dir);
        }
    }
    runtime.to_owned()
}

/// Split off `--parent-pid <pid>`; the rest are mcp.json args (ignored).
fn parse_args(args: &[String]) -> Result<(Option<u32>, Vec<String>), HooError> {
    let mut parent_pid = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--parent-pid" {
            let pid: u32 = args.get(i + 1).map_or_else(
                || Err(HooError::Usage("--parent-pid needs a value".into())),
                |v| {
                    v.parse()
                        .map_err(|_| HooError::Usage("--parent-pid needs a numeric value".into()))
                },
            )?;
            parent_pid = Some(pid);
            i += 2;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }
    Ok((parent_pid, rest))
}

async fn run_async(argv: &[String]) -> Result<(), HooError> {
    let (parent_pid, rest) = parse_args(argv)?;
    let helper_mode = parent_pid.is_some() || std::env::var("HOOCODE_HELPER_SOCKET").is_ok();

    // CLI fallback: `hoo-browser cli ...`, or bare args outside helper mode.
    if rest.first().is_some_and(|first| first == "cli") {
        client::run_cli_fallback(&rest[1..]).await?;
        return Ok(());
    }
    if !helper_mode {
        if rest.is_empty() {
            return Err(HooError::Usage(
                "usage: hoo-browser [--parent-pid <pid>] | hoo-browser cli <agent-browser args...>"
                    .into(),
            ));
        }
        client::run_cli_fallback(&rest).await?;
        return Ok(());
    }

    let Some(parent_pid) = parent_pid else {
        return Err(HooError::Usage("--parent-pid <pid> is required".into()));
    };
    let socket = PathBuf::from(env_required("HOOCODE_HELPER_SOCKET")?);
    let root_token = env_required("HOOCODE_HELPER_TOKEN")?;
    let root_agent = std::env::var("HOOCODE_AGENT_ID").unwrap_or_else(|_| "root".into());
    // The per-session runtime dir: the helper socket's parent, owned by
    // hoocode and removed at session end (C3). No /tmp fallback (M4).
    let runtime = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_owned)
        .ok_or_else(|| HooError::Usage("HOOCODE_HELPER_SOCKET has no parent dir".into()))?;
    let data_dir = data_dir(&runtime);
    backend::ensure_dir_0700(&data_dir)?;
    let backend_kind = backend::Backend::from_env();
    backend_kind.check_supported()?;
    // Downloads the pinned fork asset on first need (verified, then reused).
    let agent_browser = backend::ensure_agent_browser(&data_dir).await?;
    // The daemon dir is per session and cleaned at startup, so a crashed
    // helper's sockets never shadow the new daemon (H3). Kill stale
    // daemons from the pid files FIRST: removing the dir first would orphan
    // them with PPID 1 (they don't idle-exit while attached via --cdp).
    let sock_dir = backend::socket_dir(&runtime);
    server::stop_daemons_blocking(&agent_browser, &sock_dir);
    let _ = std::fs::remove_dir_all(&sock_dir);
    backend::ensure_dir_0700(&sock_dir)?;
    // N6: the helper-owned agent-browser config lives here (0600,
    // containing `{}`), so user config cannot change helper output.
    exec::ensure_agent_browser_config(&sock_dir).map_err(|e| {
        HooError::Usage(format!(
            "cannot create the helper-owned agent-browser config: {e}"
        ))
    })?;

    let chrome = backend::locate_chromium()?;
    let headed = backend_kind == backend::Backend::ChromiumHeaded;

    let chromium = backend::launch_chromium(&chrome, &data_dir, &runtime, headed).await?;
    eprintln!(
        "hoo-browser: agent-browser={} chromium={} cdp={}",
        agent_browser.display(),
        chrome.display(),
        chromium.endpoint
    );
    // B3: scoped (fork agent-browser) or safe (upstream) mode, chosen
    // once at startup by probing the binary (`HOO_BROWSER_AB_SCOPED`
    // forces it for tests).
    let scoped = backend::probe_ab_scoped(&agent_browser).await;
    // One startup line in the log file (not just stderr): binary version,
    // path, and the isolation mode, so a leak report can name the build.
    {
        let version = backend::agent_browser_version(&agent_browser)
            .await
            .unwrap_or_else(|| "unknown".into());
        let line = format!(
            "hoo-browser: agent-browser {} at {}, mode {}\n",
            version,
            agent_browser.display(),
            if scoped { "scoped" } else { "safe" },
        );
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(data_dir.join("hoo-browser.log"))
        {
            use std::io::Write as _;
            let _ = log.write_all(line.as_bytes());
        }
    }
    let helper = server::Helper::new(
        agent_browser,
        chromium.endpoint.clone(),
        data_dir,
        sock_dir,
        root_token,
        root_agent,
    );
    helper.set_scoped(scoped);
    if !scoped {
        eprintln!(
            "hoo-browser: safe mode — the agent-browser here is upstream, not the fork with tab scoping. \
             Lease closes take only the lease's bound tab, BrowserTabs list shows only your own tabs, \
             and browser_cli tab is refused. For full isolation use the fork agent-browser (see README)."
        );
    }
    helper
        .set_chromium(chromium.child, chromium.profile_lock)
        .await;

    // The helper dies with its parent (spec B2): kill the browser tree
    // first, then close leases under a hard cap and exit fast (N1).
    // `process::exit` skips destructors, so `kill_on_drop` would not fire.
    let watcher = helper.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            // Without its browser the helper can do nothing. It ends, and the next call starts a
            // new one.
            if !parent_alive(parent_pid) || watcher.browser_closed().await {
                watcher.shutdown_fast().await;
                std::process::exit(0);
            }
        }
    });

    // SIGTERM/SIGINT run the same fast shutdown (N1): the supervisor
    // kills the helper on uninstall/upgrade, and the default disposition
    // would kill only the helper, orphaning Chromium (stale profile lock)
    // and the leases' windows. Killpg takes the browser tree first, the
    // capped lease close keeps us under hoocode's ~2 s wait, and the exit
    // code stays 0 so a plain stop is not reported as a crash.
    let signaled = helper.clone();
    tokio::spawn(watch_signals(signaled));

    // Idle leases close themselves; the Chromium child dies with us.
    tokio::spawn(server::sweep_loop(helper.clone()));
    server::serve(helper, socket).await
}

/// Wait for SIGTERM or SIGINT, then run the sessionEnding fast shutdown
/// and exit 0. Installed alongside the parent-death watcher so every
/// supervisor-initiated stop cleans up the same way.
async fn watch_signals(helper: server::Helper) {
    use tokio::signal::unix::{signal, SignalKind};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return;
    };
    let Ok(mut interrupt) = signal(SignalKind::interrupt()) else {
        return;
    };
    tokio::select! {
        _ = term.recv() => {},
        _ = interrupt.recv() => {},
    }
    helper.shutdown_fast().await;
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_alive_sees_live_and_dead_pids() {
        // Our own pid is alive; a pid above any real pid_max (2^22) is not.
        // (u32::MAX would wrap to -1 as pid_t and signal everything, so a
        // large-but-valid pid is used instead.)
        assert!(parent_alive(std::process::id()));
        assert!(!parent_alive(2_000_000_000));
    }

    #[test]
    fn parent_pid_arg_parses_and_rejects() {
        assert_eq!(
            parse_args(&["--parent-pid".to_owned(), "42".to_owned()]).unwrap(),
            (Some(42), vec![])
        );
        assert!(parse_args(&["--parent-pid".to_owned()]).is_err());
        assert!(parse_args(&["--parent-pid".to_owned(), "nope".to_owned()]).is_err());
    }
}
