//! `/update`: check for a newer release, install it and restart into it
//! (`docs/design/agent.md` §"Update command"). The download and the package
//! manager run on a worker thread: the archives are tens of megabytes and the
//! managers take seconds, so the UI never blocks. The outcome comes back as an
//! [`AppEvent::UpdateDone`], which wakes the loop.
//!
//! A release that installed and was checked to start is restarted into once
//! the session is idle: no turn, compaction, `!` command, background job or
//! subagent running, and nothing typed in the editor. The loop then quits as
//! for a fatal exit (no end-of-shift card), the ordered shutdown flushes and
//! releases the session and restores the terminal, and the binary's `main`
//! execs the new program with the same flags and `--session <file>`.

use super::*;

/// A release installed by `/update`, waiting for the session to go idle.
pub(super) struct PendingRestart {
    program: std::path::PathBuf,
    version: String,
    /// The wait was announced, so it is not announced again each pass.
    announced: bool,
}

/// What still runs and would be cut off by a restart, as words for the wait
/// notice; empty when the session is idle.
fn busy_words(turn: bool, bash: bool, jobs: usize, subagents: usize, typed: bool) -> Vec<String> {
    let mut busy = Vec::new();
    if turn {
        busy.push("the current turn".to_string());
    }
    if bash {
        busy.push("the ! command".to_string());
    }
    match jobs {
        0 => {}
        1 => busy.push("1 background job".to_string()),
        n => busy.push(format!("{n} background jobs")),
    }
    match subagents {
        0 => {}
        1 => busy.push("1 subagent".to_string()),
        n => busy.push(format!("{n} subagents")),
    }
    if typed {
        busy.push("the message you are typing".to_string());
    }
    busy
}

/// `a`, `a and b`, `a, b and c`.
fn join_words(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

impl Mode {
    /// `/update [--check]`: install the latest release, or only report it.
    pub(super) fn handle_update_command(&mut self, text: &str) {
        let args = text
            .trim()
            .trim_start_matches('/')
            .strip_prefix("update")
            .unwrap_or("")
            .trim();
        match args {
            "--help" | "-h" => self.show_record(
                "Usage: /update [--check]\nUpdate hoocode to the latest release and restart \
                into it. With no flag it checks, installs and restarts; --check only reports.",
            ),
            "--check" => self.start_update(true),
            "" => self.start_update(false),
            _ => self.show_warning("Usage: /update [--check]"),
        }
    }

    /// Status now, outcome later: the worker sends `UpdateDone`.
    fn start_update(&mut self, check_only: bool) {
        if hoocode_code_paths::is_offline_mode() {
            self.show_warning("Offline mode is on: unset HOOCODE_OFFLINE to update.");
            return;
        }
        if self.update_running {
            self.show_warning("An update is already running.");
            return;
        }
        if let Some(pending) = &self.pending_restart {
            let message = format!(
                "hoocode {} is installed and restarts when the session is idle.",
                pending.version
            );
            self.show_record(&message);
            return;
        }
        self.show_status(if check_only {
            "Checking for updates…"
        } else {
            "Updating hoocode…"
        });
        let tx = self.tx.clone();
        let worker = hoocode_runtime::spawn_named_thread("hoocode-update", move || {
            let outcome = if check_only {
                hoocode_code_update::check_update_message()
                    .map(hoocode_code_update::UpdateOutcome::Message)
            } else {
                hoocode_code_update::install_update()
            };
            let _ = tx.send(AppEvent::UpdateDone(outcome));
        });
        match worker {
            Ok(_) => self.update_running = true,
            Err(_) => self
                .show_warning("Could not start the update. Try `hoocode update` from the shell."),
        }
    }

    /// The worker's outcome: shown in the chat, and a restart planned when a
    /// release was installed and its program checked.
    pub(super) fn finish_update(
        &mut self,
        outcome: Result<hoocode_code_update::UpdateOutcome, String>,
    ) {
        self.update_running = false;
        let (report, version, program) = match outcome {
            Err(error) => {
                self.show_warning(&format!("Update failed: {error}"));
                return;
            }
            Ok(hoocode_code_update::UpdateOutcome::Message(message)) => {
                self.show_record(&message);
                return;
            }
            Ok(hoocode_code_update::UpdateOutcome::Installed {
                report,
                version,
                restart,
            }) => (report, version, restart),
        };
        // `--no-session` keeps the conversation in memory only: a restart
        // would lose it, so it waits for the user.
        let unsaved = self.session.session_file().is_none() && !self.session.messages().is_empty();
        match program {
            Some(program) if !unsaved => {
                self.show_record(&report);
                self.pending_restart = Some(PendingRestart {
                    program,
                    version,
                    announced: false,
                });
                self.tick_pending_restart();
            }
            Some(_) => self.show_record(&format!(
                "{report}\nThis session is not saved (--no-session), so hoocode does not \
                restart on its own. Restart it to run {version}."
            )),
            None => self.show_record(&format!(
                "{report}\nRestart hoocode to run {version}: the new program could not be \
                found or did not start from here."
            )),
        }
    }

    /// Once per loop pass: restart into the installed release when nothing
    /// would be cut off, else say once what it waits for. Cheap when nothing
    /// is pending (one `Option` check).
    pub(super) fn tick_pending_restart(&mut self) {
        if self.pending_restart.is_none() || self.exit_requested {
            return;
        }
        let jobs = hoocode_code_tool_bash::jobs::running_job_count();
        let subagents = hoocode_code_subagents::instance::peek_subagent_pool()
            .map_or(0, |pool| pool.running_count() + pool.queued_count());
        let busy = busy_words(
            self.session.is_streaming()
                || self.session.is_retrying()
                || self.session.is_compacting()
                || self.prompt_pending,
            self.session.is_bash_running(),
            jobs,
            subagents,
            !self.editor.borrow().editor.get_text().trim().is_empty(),
        );
        let Some(pending) = self.pending_restart.as_mut() else {
            return;
        };
        if !busy.is_empty() {
            if !pending.announced {
                pending.announced = true;
                let message = format!(
                    "Restarting into hoocode {} once {} {}.",
                    pending.version,
                    join_words(&busy),
                    if busy.len() == 1 { "ends" } else { "end" }
                );
                self.show_status(&message);
            }
            return;
        }
        let Some(pending) = self.pending_restart.take() else {
            return;
        };
        self.show_status(&format!("Restarting into hoocode {}…", pending.version));
        hoocode_code_update::request_restart(hoocode_code_update::Restart {
            program: pending.program,
            session_file: self.session.session_file(),
            version: pending.version,
        });
        // As for a fatal exit: no end-of-shift card, and Herdr keeps the
        // agent's resume command.
        self.exit_requested = true;
        self.user_quit = false;
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::test_mode;
    use super::*;

    fn installed(restart: Option<&str>) -> Result<hoocode_code_update::UpdateOutcome, String> {
        Ok(hoocode_code_update::UpdateOutcome::Installed {
            report: "Updated hoocode 1.0.8 → 1.0.9.".into(),
            version: "1.0.9".into(),
            restart: restart.map(std::path::PathBuf::from),
        })
    }

    #[test]
    fn an_installed_release_restarts_once_nothing_is_typed() {
        let dir = tempfile::tempdir().unwrap();
        let mut mode = test_mode(Some(dir.path()));
        mode.editor.borrow_mut().editor.set_text("half a thought");
        mode.update_running = true;
        mode.finish_update(installed(Some("/opt/hoocode")));
        assert!(!mode.update_running);
        // The draft would be lost: the restart waits, and says so once.
        assert!(!mode.exit_requested);
        assert!(mode.pending_restart.as_ref().is_some_and(|p| p.announced));
        assert_eq!(hoocode_code_update::take_restart(), None);
        // A second /update while it waits starts nothing.
        mode.handle_update_command("/update");
        assert!(!mode.update_running);
        mode.editor.borrow_mut().editor.set_text("");
        mode.tick_pending_restart();
        assert!(mode.exit_requested && !mode.user_quit);
        assert!(mode.pending_restart.is_none());
        let restart = hoocode_code_update::take_restart().unwrap();
        assert_eq!(restart.program, std::path::PathBuf::from("/opt/hoocode"));
        assert_eq!(restart.version, "1.0.9");
        assert_eq!(restart.session_file, mode.session.session_file());
        assert!(restart.session_file.is_some());
    }

    #[test]
    fn without_a_checked_program_the_user_restarts_by_hand() {
        let mut mode = test_mode(None);
        mode.update_running = true;
        mode.finish_update(installed(None));
        assert!(!mode.update_running && !mode.exit_requested);
        assert!(mode.pending_restart.is_none());
        mode.finish_update(Err("no network".into()));
        mode.finish_update(Ok(hoocode_code_update::UpdateOutcome::Message(
            "hoocode is up to date (1.0.9).".into(),
        )));
        assert!(!mode.exit_requested);
        assert_eq!(hoocode_code_update::take_restart(), None);
    }

    #[test]
    fn the_wait_names_what_still_runs() {
        assert!(busy_words(false, false, 0, 0, false).is_empty());
        assert_eq!(
            join_words(&busy_words(true, false, 2, 1, true)),
            "the current turn, 2 background jobs, 1 subagent and the message you are typing"
        );
        assert_eq!(
            join_words(&busy_words(false, true, 0, 0, false)),
            "the ! command"
        );
        assert_eq!(
            join_words(&busy_words(false, false, 1, 3, false)),
            "1 background job and 3 subagents"
        );
    }
}
