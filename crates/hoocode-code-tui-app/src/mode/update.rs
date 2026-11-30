//! `/update`: check for a newer release and install it (`docs/design/agent.md`
//! §"Update command"). The download and the package manager run on a worker
//! thread: the archives are tens of megabytes and the managers take seconds,
//! so the UI never blocks. The outcome comes back as a notification, which the
//! mode shows as a record in the chat.

use super::*;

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
                "Usage: /update [--check]\nUpdate hoocode to the latest release. \
                With no flag it checks and installs; --check only reports.",
            ),
            "--check" => self.start_update(true),
            "" => self.start_update(false),
            _ => self.show_warning("Usage: /update [--check]"),
        }
    }

    /// Status now, outcome later: the worker notifies, and the mode shows the
    /// notification as a record in the chat.
    fn start_update(&mut self, check_only: bool) {
        if hoocode_code_paths::is_offline_mode() {
            self.show_warning("Offline mode is on: unset HOOCODE_OFFLINE to update.");
            return;
        }
        self.show_status(if check_only {
            "Checking for updates…"
        } else {
            "Updating hoocode…"
        });
        let outcome = hoocode_runtime::spawn_named_thread("hoocode-update", move || {
            if check_only {
                match hoocode_code_update::check_update_message() {
                    Ok(message) => message,
                    Err(error) => format!("Update check failed: {error}"),
                }
            } else {
                match hoocode_code_update::perform_update() {
                    Ok(message) => message,
                    Err(error) => format!("Update failed: {error}"),
                }
            }
        });
        if outcome.is_err() {
            self.show_warning("Could not start the update. Try `hoocode update` from the shell.");
        }
    }
}
