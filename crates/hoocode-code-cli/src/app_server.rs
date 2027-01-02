//! `hoocode app-server [--listen URL] [hoocode flags]`: serve this folder's
//! sessions over the Codex app-server protocol. See
//! `docs/design/app-server.md`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hoocode_app_server::transport::{self, Listen};
use hoocode_app_server::{
    AppServer, ModelEntry, SavedSession, ScopedInfo, ServerConfig, SessionFactory, SessionHooks,
};
use hoocode_code_agent_session::AgentSession;

use crate::app_server_sessions;
use crate::runtime::{app_server_auth, async_runtime, AppServerSessions};

const USAGE: &str = "Usage: hoocode app-server [--listen URL] [hoocode options]

Serve this folder's hoocode sessions over the Codex app-server protocol.

  --listen URL    stdio:// (default), unix:// (default socket) or unix://PATH
                  Default socket: ~/.hoocode/app-server-control/app-server-control.sock

Other options (--model, --session-dir, --tools, ...) apply to every thread.
";

impl SessionFactory for AppServerSessions {
    fn create(&self, model: Option<&str>, hooks: SessionHooks) -> Result<AgentSession, String> {
        AppServerSessions::create(self, model, hooks)
    }

    fn open(
        &self,
        path: &Path,
        model: Option<&str>,
        hooks: SessionHooks,
    ) -> Result<AgentSession, String> {
        AppServerSessions::open(self, path, model, hooks)
    }

    fn list(&self) -> Vec<SavedSession> {
        let mut sessions: Vec<SavedSession> =
            hoocode_code_session::list_sessions(self.sessions_dir(), None)
                .unwrap_or_default()
                .into_iter()
                .map(|s| SavedSession {
                    id: s.id,
                    path: s.path,
                    cwd: s.cwd,
                    name: s.name,
                    preview: s.first_message,
                    created: s.created.timestamp(),
                    modified: s.modified.timestamp(),
                })
                .collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.modified));
        sessions
    }

    fn models(&self) -> Vec<ModelEntry> {
        AppServerSessions::models(self)
    }

    fn scoped(&self, name: &str) -> Result<Option<ScopedInfo>, String> {
        AppServerSessions::scoped(self, name)
    }

    fn resolve_model(&self, name: &str) -> Option<hoocode_ai_types::Model> {
        AppServerSessions::resolve_model(self, name)
    }

    fn subagents(&self, file: &Path, since_ms: i64) -> Vec<hoocode_app_server::Subagent> {
        app_server_sessions::subagents(file, since_ms)
    }

    fn closed(&self, session: &AgentSession) {
        AppServerSessions::closed(self, session);
    }
}

/// The default control socket.
pub fn default_socket() -> PathBuf {
    hoocode_code_paths::agent_dir()
        .join("app-server-control")
        .join("app-server-control.sock")
}

/// Split `--listen URL` / `--listen=URL` out of `argv`.
fn take_listen(argv: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut listen = None;
    let mut rest = Vec::new();
    let mut iter = argv.iter();
    while let Some(arg) = iter.next() {
        if arg == "--listen" {
            listen = Some(
                iter.next()
                    .cloned()
                    .ok_or_else(|| "--listen needs a URL".to_string())?,
            );
        } else if let Some(url) = arg.strip_prefix("--listen=") {
            listen = Some(url.to_string());
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((listen, rest))
}

/// `argv` is everything after `app-server`.
pub fn run(argv: &[String], err: &mut dyn Write) -> i32 {
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        let _ = write!(err, "{USAGE}");
        return 0;
    }
    let (listen, rest) = match take_listen(argv) {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "Error: {e}\n\n{USAGE}");
            return 1;
        }
    };
    let listen =
        match transport::parse_listen(listen.as_deref().unwrap_or("stdio://"), &default_socket()) {
            Ok(l) => l,
            Err(e) => {
                let _ = writeln!(err, "Error: {e}");
                return 1;
            }
        };
    let args = crate::args::parse_args(&rest);
    if !args.unknown_flags.is_empty() {
        let names: Vec<String> = args
            .unknown_flags
            .iter()
            .map(|(name, _)| format!("--{name}"))
            .collect();
        let _ = writeln!(err, "{}\n\n{USAGE}", crate::unknown_option_error(&names));
        return 1;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let settings = crate::load_settings();
    let session_dir = crate::session_flags::session_dir(&args, &settings);
    // stdout carries the protocol in stdio mode; nothing else may print there.
    hoocode_code_agent_session::output_guard::take_over_stdout();
    crate::runtime::install_oauth_providers();
    // A thread's own policy and sandbox bind its subagents too, so they ask about every call
    // that could need approval. Children inherit this, at every depth.
    std::env::set_var(hoocode_code_permissions::CONFIRM_ALL_ENV, "1");

    let sessions = AppServerSessions {
        args,
        cwd: cwd.clone(),
        session_dir,
        auth: app_server_auth(),
    };
    let config = ServerConfig {
        version: crate::VERSION.to_string(),
        home: hoocode_code_paths::agent_dir()
            .to_string_lossy()
            .into_owned(),
        cwd,
    };
    let result = async_runtime().block_on(async move {
        let server = AppServer::new(config, Arc::new(sessions));
        hoocode_code_subagents::instance::set_clearance_relay(Some(server.clearance_relay()));
        let told = server.clone();
        let _watch = app_server_sessions::watch_subagents(move || told.subagents_changed());
        let result = match listen {
            Listen::Stdio => {
                transport::serve_stdio(server.handler()).await;
                Ok(())
            }
            #[cfg(unix)]
            Listen::Unix(path) => {
                eprintln!("hoocode app-server listening on unix://{}", path.display());
                transport::serve_unix_until_ctrl_c(server.handler(), &path).await
            }
            #[cfg(not(unix))]
            Listen::Unix(_) => Err(std::io::Error::other(
                "unix sockets are not supported on this platform",
            )),
        };
        server.shutdown().await;
        app_server_sessions::close_all_sessions().await;
        result
    });
    // Write out what the shutdown persisted (the results for cut-short calls).
    let _ =
        hoocode_code_session::flush_session_writes(hoocode_code_session::SESSION_FLUSH_DEADLINE);
    match result {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "Error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_unknown_option_is_named_then_the_usage_follows() {
        let mut err = Vec::new();
        assert_eq!(run(&strings(&["--bogus"]), &mut err), 1);
        let text = String::from_utf8(err).unwrap();
        assert!(
            text.starts_with("Error: Unknown option: --bogus\n\nUsage: hoocode app-server"),
            "{text}"
        );
    }

    #[test]
    fn listen_is_taken_out_of_the_hoocode_flags() {
        let (listen, rest) =
            take_listen(&strings(&["--model", "x", "--listen", "unix://"])).unwrap();
        assert_eq!(listen.as_deref(), Some("unix://"));
        assert_eq!(rest, strings(&["--model", "x"]));
        let (listen, _) = take_listen(&strings(&["--listen=stdio://"])).unwrap();
        assert_eq!(listen.as_deref(), Some("stdio://"));
        assert!(take_listen(&strings(&["--listen"])).is_err());
    }
}
