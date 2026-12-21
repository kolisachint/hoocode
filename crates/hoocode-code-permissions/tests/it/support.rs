//! Shared test helpers: an empty agent dir, isolated from the developer's config.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// Serializes tests that redirect the agent dir: it is process-global, and
/// `cargo test` runs tests in one process while nextest gives each its own.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Points `HOOCODE_CODING_AGENT_DIR` at an empty temp dir, restoring the
/// previous value on drop. The permission gate reads `hoo-config.json` from
/// the agent dir, so a developer's `skip_permissions: true` cannot leak in.
pub struct EmptyAgentDir {
    _guard: MutexGuard<'static, ()>,
    saved: Option<std::ffi::OsString>,
    dir: tempfile::TempDir,
}

impl EmptyAgentDir {
    pub fn new() -> Self {
        let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let saved = std::env::var_os("HOOCODE_CODING_AGENT_DIR");
        std::env::set_var("HOOCODE_CODING_AGENT_DIR", dir.path());
        Self {
            _guard: guard,
            saved,
            dir,
        }
    }

    /// Where the global `hoo-config.json` would be written.
    pub fn config_path(&self) -> PathBuf {
        self.dir.path().join("hoo-config.json")
    }
}

impl Drop for EmptyAgentDir {
    fn drop(&mut self) {
        match &self.saved {
            Some(value) => std::env::set_var("HOOCODE_CODING_AGENT_DIR", value),
            None => std::env::remove_var("HOOCODE_CODING_AGENT_DIR"),
        }
    }
}
