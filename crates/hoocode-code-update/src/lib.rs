//! Startup version check and the `hoocode update` command.
//!
//! At most once a day the interactive mode asks the npm registry for the latest
//! `hoocode` (the scoped `@kolisachint/hoocode` is the same release). The
//! request runs on the IO runtime and its result reaches the TUI over a
//! channel, so startup never waits for the network. The last check time and the
//! latest version seen are kept in `<agent dir>/version-check.json`: a newer
//! release is still announced on later starts without another request.
//!
//! Print, json and rpc modes never check. `hoocode update` (and `/update` in a
//! session) checks for a newer release and installs it: the release archive is
//! downloaded, checked against the release's `SHA256SUMS` and swapped over the
//! running binary for curl and direct installs, while npm, bun and pip installs
//! are updated through their own package manager. There is no Windows build
//! yet, so a Windows binary can only be told how it was installed.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The npm registry's `latest` document for the package.
pub const REGISTRY_LATEST_URL: &str = "https://registry.npmjs.org/hoocode/latest";
/// The curl installer (`docs/design/distribution.md`, channel 4).
pub const CURL_UPDATE_COMMAND: &str =
    "curl -fsSL https://kolisachint.github.io/hoocode/install.sh | sh";
pub const NPM_UPDATE_COMMAND: &str = "npm install -g hoocode@latest";
pub const BUN_UPDATE_COMMAND: &str = "bun add -g hoocode@latest";
/// `pip install hoocode` ships a launcher that downloads the real binary into
/// the user cache dir on first run (`pypi/src/hoocode/launcher.py`), so the
/// binary is refreshed through pip.
pub const PIP_UPDATE_COMMAND: &str = "pip install -U hoocode";
/// The scoped package (`@kolisachint/hoocode`) ships the same bins, so it is
/// updated under its own name: `npm install -g hoocode@latest` beside it fails
/// on the bins both own.
pub const NPM_SCOPED_UPDATE_COMMAND: &str = "npm install -g @kolisachint/hoocode@latest";
pub const BUN_SCOPED_UPDATE_COMMAND: &str = "bun add -g @kolisachint/hoocode@latest";
/// `pipx install hoocode` keeps hoocode in its own venv, which `pip install -U`
/// never reaches.
pub const PIPX_UPDATE_COMMAND: &str = "pipx upgrade hoocode";
pub const UV_TOOL_UPDATE_COMMAND: &str = "uv tool upgrade hoocode";
/// The pip launcher sets this to its `sys.executable` before it runs the
/// binary, so an update reinstalls into the same Python (`launcher.py`).
pub const LAUNCHER_PYTHON_ENV: &str = "HOOCODE_LAUNCHER_PYTHON";
/// A package manager that has not finished by then is stopped, so `/update`
/// never waits forever on a hung network or a prompt.
const PACKAGE_MANAGER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// `--version` of a downloaded binary answers at once; anything slower is broken.
const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// Release archives live under the tag: `v{version}/hoocode-{target}.tar.gz`
/// next to a `SHA256SUMS` file.
pub const GITHUB_RELEASE_BASE_URL: &str =
    "https://github.com/kolisachint/hoocode/releases/download";
/// Every target with a prebuilt release archive (`.github/workflows/binaries.yml`).
pub const KNOWN_TARGETS: &[&str] = &[
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
];
/// One check a day.
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// The whole request, body included. Errors are silent, so this only bounds the wait.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// One archive download, body included. The archives are ~15 MiB; five
/// seconds would fail slow links that the installer (curl, no timeout) allows.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const STATE_FILE: &str = "version-check.json";

/// `major.minor.patch` from a version string. A leading `v` and any pre-release or
/// build suffix are dropped; anything else that is not three numbers is `None`.
pub fn parse_version(text: &str) -> Option<[u64; 3]> {
    let core = text.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut out = [0; 3];
    for slot in &mut out {
        *slot = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Whether `text` is a pre-release (`1.2.3-beta.1`). Build metadata (`+...`) does not count.
fn is_prerelease(text: &str) -> bool {
    let core = text.trim().trim_start_matches('v');
    core.split('+')
        .next()
        .is_some_and(|core| core.contains('-'))
}

/// Whether `latest` is a newer release than `running`. Unparseable input is never newer.
/// On the same `major.minor.patch`, a release is newer than its own pre-release
/// (`1.0.0` after `1.0.0-beta.1`). Two pre-releases of one version are not ordered.
pub fn is_newer(latest: &str, running: &str) -> bool {
    match (parse_version(latest), parse_version(running)) {
        (Some(l), Some(r)) if l == r => !is_prerelease(latest) && is_prerelease(running),
        (Some(latest), Some(running)) => latest > running,
        _ => false,
    }
}

/// The startup check runs only in interactive mode, when offline mode is off and
/// the `checkForUpdates` setting is on.
pub fn check_enabled(interactive: bool, offline: bool, setting_enabled: bool) -> bool {
    interactive && !offline && setting_enabled
}

/// Whether a check is due at `now` (unix seconds). A last-check time in the future
/// (a clock moved back) counts as due.
pub fn check_due(last_checked: Option<u64>, now: u64) -> bool {
    match last_checked {
        None => true,
        Some(last) if last > now => true,
        Some(last) => now - last >= CHECK_INTERVAL_SECS,
    }
}

/// What is kept between starts.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckState {
    /// Unix seconds of the last attempt (recorded before the request).
    pub checked_at: Option<u64>,
    /// The latest version the registry reported on the last successful check.
    pub latest: Option<String>,
}

/// Reads the state text; anything unreadable is an empty state.
pub fn parse_state(text: &str) -> CheckState {
    serde_json::from_str(text).unwrap_or_default()
}

pub fn render_state(state: &CheckState) -> String {
    serde_json::to_string(state).unwrap_or_default()
}

/// The `version` of a registry `latest` document, when it is a version.
pub fn parse_registry_latest(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let version = value.get("version")?.as_str()?.trim();
    parse_version(version).map(|_| version.to_string())
}

/// How this binary was installed, from its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMethod {
    /// Under the curl installer's `bin` directory.
    Curl,
    /// Inside a `node_modules` tree installed by npm.
    Npm,
    /// Inside a `node_modules` tree under bun's global store.
    Bun,
    /// The pip launcher's cached binary in the user cache dir.
    Pip,
    /// Anywhere else: source builds and manual installs. Updated in place when
    /// the platform has a prebuilt binary, told how otherwise.
    Other,
}

/// The install method for an executable at `exe`. `curl_bin_dir` is the curl
/// installer's `bin` directory.
pub fn install_method(exe: &Path, curl_bin_dir: &Path) -> InstallMethod {
    if exe.starts_with(curl_bin_dir) {
        return InstallMethod::Curl;
    }
    let parts: Vec<&str> = exe.iter().filter_map(|part| part.to_str()).collect();
    if !parts.contains(&"node_modules") {
        if is_pip_cache_path_parts(&parts) {
            return InstallMethod::Pip;
        }
        return InstallMethod::Other;
    }
    if parts.contains(&".bun") {
        InstallMethod::Bun
    } else {
        InstallMethod::Npm
    }
}

/// Whether path parts are the pip launcher's cached binary:
/// `<cache>/hoocode/<version>/<target>/hoocode` (`HOOCODE_CACHE_DIR` or
/// `~/.cache/hoocode` by default; `pypi/src/hoocode/launcher.py`).
fn is_pip_cache_path_parts(parts: &[&str]) -> bool {
    parts.windows(4).any(|window| {
        window[0] == "hoocode"
            && parse_version(window[1]).is_some()
            && KNOWN_TARGETS.contains(&window[2])
            && window[3] == "hoocode"
    })
}

/// The update command for an install method; `None` when there is no known one.
pub fn update_command(method: InstallMethod) -> Option<&'static str> {
    match method {
        InstallMethod::Curl => Some(CURL_UPDATE_COMMAND),
        InstallMethod::Npm => Some(NPM_UPDATE_COMMAND),
        InstallMethod::Bun => Some(BUN_UPDATE_COMMAND),
        InstallMethod::Pip => Some(PIP_UPDATE_COMMAND),
        InstallMethod::Other => None,
    }
}

/// The release target for this build, or `None` where there is no prebuilt
/// binary. Windows has none today: `binaries.yml` ships macOS and Linux only.
pub fn current_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        _ => None,
    }
}

/// `hoocode-{target}.tar.gz`, the release archive name for a target.
pub fn release_asset_name(target: &str) -> String {
    format!("hoocode-{target}.tar.gz")
}

/// The download URL of a release archive (`version` with or without a leading `v`).
pub fn release_asset_url(version: &str, target: &str) -> String {
    let version = version.trim().trim_start_matches('v');
    format!(
        "{GITHUB_RELEASE_BASE_URL}/v{version}/{}",
        release_asset_name(target)
    )
}

/// The `SHA256SUMS` file shipped next to a release's archives.
pub fn release_sums_url(version: &str) -> String {
    let version = version.trim().trim_start_matches('v');
    format!("{GITHUB_RELEASE_BASE_URL}/v{version}/SHA256SUMS")
}

/// `bin` under the curl installer's root: `HOOCODE_INSTALL_DIR` or `~/.hoocode`, as
/// `scripts/install.sh` reads it.
pub fn curl_bin_dir() -> PathBuf {
    let root = hoocode_code_paths::env_override("INSTALL_DIR")
        .map(|dir| hoocode_code_paths::expand_tilde_path(&dir))
        .unwrap_or_else(|| {
            hoocode_code_paths::home_dir().join(hoocode_code_paths::CONFIG_DIR_NAME)
        });
    root.join("bin")
}

/// The path of the running binary, without the Linux ` (deleted)` suffix.
///
/// When the binary is replaced while this process runs (a previous `hoocode
/// update` or `install.sh` re-ran under it), the kernel keeps the old inode
/// alive for this process and `std::env::current_exe()` (via `/proc/self/exe`)
/// reads back as `<path> (deleted)`. Using that verbatim would detect the
/// install correctly but then install to a sibling file literally named
/// `hoocode (deleted)` instead of replacing `hoocode`.
pub fn running_exe_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(strip_deleted_suffix(&exe))
}

/// Drop a trailing ` (deleted)` kernel marker from an executable path.
fn strip_deleted_suffix(path: &Path) -> PathBuf {
    const MARKER: &str = " (deleted)";
    let text = path.to_string_lossy();
    if let Some(stripped) = text.strip_suffix(MARKER) {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// [`install_method`] after resolving symlinks on both sides. Some platforms report
/// the path the binary was launched by (npm's and bun's bin links), not its real
/// location under `node_modules`. A path that cannot be resolved is used as it is.
pub fn install_method_resolved(exe: &Path, curl_bin_dir: &Path) -> InstallMethod {
    // Strip the Linux ` (deleted)` marker before resolving: the suffixed path
    // never exists on disk, so canonicalize would fall back to the wrong name.
    let resolve = |path: &Path| {
        let cleaned = strip_deleted_suffix(path);
        std::fs::canonicalize(&cleaned).unwrap_or(cleaned)
    };
    install_method(&resolve(exe), &resolve(curl_bin_dir))
}

/// [`install_method`] for the running binary, if it can be found.
/// Strips the Linux ` (deleted)` suffix first: when the binary was replaced
/// while this process runs, `/proc/self/exe` reads back as `<path> (deleted)`.
pub fn current_install_method() -> Option<InstallMethod> {
    let exe = running_exe_path()?;
    Some(install_method_resolved(&exe, &curl_bin_dir()))
}

/// The update command for the running binary, if its install method has one.
/// It names the package that was installed (scoped or not) and the Python tool
/// that installed it (pip, pipx or uv), so the notice shows a command that works.
pub fn current_update_command() -> Option<&'static str> {
    let method = current_install_method()?;
    let exe = running_exe_path()?;
    update_command_in(method, &manager_context(&exe))
}

/// What a package manager install looks like beyond its method.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ManagerContext {
    /// `@kolisachint/hoocode` was installed, not `hoocode`.
    pub npm_scoped: bool,
    /// The Python the pip launcher runs under ([`LAUNCHER_PYTHON_ENV`]).
    pub python: Option<PathBuf>,
}

/// Which tool owns the Python the pip launcher runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PythonTool {
    /// A pipx venv (`.../pipx/venvs/hoocode/bin/python`).
    Pipx,
    /// A uv tool env (`.../uv/tools/hoocode/bin/python`).
    UvTool,
    /// Any other Python: pip through that interpreter.
    Pip,
}

/// [`PythonTool`] from the interpreter path, as the launcher reported it (not
/// resolved: a venv's `python` links to the base interpreter).
pub(crate) fn python_tool(python: &Path) -> PythonTool {
    let parts: Vec<&str> = python.iter().filter_map(|part| part.to_str()).collect();
    let has_pair = |first: &str, second: &str| {
        parts
            .windows(2)
            .any(|pair| pair[0] == first && pair[1] == second)
    };
    if parts.contains(&"pipx") && parts.contains(&"venvs") {
        PythonTool::Pipx
    } else if has_pair("uv", "tools") {
        PythonTool::UvTool
    } else {
        PythonTool::Pip
    }
}

/// The context of the running binary at `exe`: which npm package holds it and
/// which Python started it.
pub(crate) fn manager_context(exe: &Path) -> ManagerContext {
    let real = real_binary_path(exe);
    ManagerContext {
        npm_scoped: npm_package_is_scoped(&real, &|path| path.exists()),
        // Only an absolute path to a file: the value picks the program the
        // update runs.
        python: std::env::var_os(LAUNCHER_PYTHON_ENV)
            .map(PathBuf::from)
            .filter(|python| python.is_absolute() && python.is_file()),
    }
}

/// Whether the npm or bun install at `exe` is the scoped `@kolisachint/hoocode`.
/// npm nests the platform package under the package that was installed
/// (`node_modules/@kolisachint/hoocode/node_modules/...`); bun hoists it, so
/// then the package beside it in the same `node_modules` tells.
pub(crate) fn npm_package_is_scoped(exe: &Path, exists: &dyn Fn(&Path) -> bool) -> bool {
    let parts: Vec<&std::ffi::OsStr> = exe.iter().collect();
    let Some(first) = parts.iter().position(|part| *part == "node_modules") else {
        return false;
    };
    match (parts.get(first + 1), parts.get(first + 2)) {
        (Some(scope), Some(name)) if *scope == "@kolisachint" && *name == "hoocode" => true,
        (Some(name), _) if *name == "hoocode" => false,
        _ => {
            let root: PathBuf = parts[..=first].iter().collect();
            exists(&root.join("@kolisachint/hoocode/package.json"))
                && !exists(&root.join("hoocode/package.json"))
        }
    }
}

/// The update command to show for an install, in its context.
pub(crate) fn update_command_in(
    method: InstallMethod,
    context: &ManagerContext,
) -> Option<&'static str> {
    match method {
        InstallMethod::Npm if context.npm_scoped => Some(NPM_SCOPED_UPDATE_COMMAND),
        InstallMethod::Bun if context.npm_scoped => Some(BUN_SCOPED_UPDATE_COMMAND),
        InstallMethod::Pip => match context.python.as_deref().map(python_tool) {
            Some(PythonTool::Pipx) => Some(PIPX_UPDATE_COMMAND),
            Some(PythonTool::UvTool) => Some(UV_TOOL_UPDATE_COMMAND),
            Some(PythonTool::Pip) | None => Some(PIP_UPDATE_COMMAND),
        },
        _ => update_command(method),
    }
}

/// A newer release than the running one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateAvailable {
    pub running: String,
    pub latest: String,
    pub command: Option<&'static str>,
}

/// The notice for `latest` when it is newer than `running`.
pub fn available_update(
    latest: Option<&str>,
    running: &str,
    command: Option<&'static str>,
) -> Option<UpdateAvailable> {
    let latest = latest?;
    is_newer(latest, running).then(|| UpdateAvailable {
        running: running.to_string(),
        latest: latest.to_string(),
        command,
    })
}

/// Title and body rows of the startup notice.
pub fn notice_text(update: &UpdateAvailable) -> (String, Vec<String>) {
    let title = format!(
        "hoocode {} is available (you have {})",
        update.latest, update.running
    );
    let body = match update.command {
        Some(command) => vec![format!("Update: {command}")],
        None => vec!["Update hoocode with the tool you installed it with.".to_string()],
    };
    (title, body)
}

/// What `perform_update` will do, decided before touching anything. The plan is
/// pure so tests cover it without network or a binary to replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdatePlan {
    /// Already on the latest release.
    UpToDate,
    /// Swap the running binary for the release archive of `target`.
    ReplaceBinary { target: &'static str },
    /// Reinstall through the package manager of the install method.
    PackageManager(InstallMethod),
    /// No prebuilt binary and no package manager: only words are offered.
    Manual,
}

/// [`UpdatePlan`] for a check result. `target` is [`current_target`]: `None`
/// where there is no prebuilt binary (Windows today).
pub(crate) fn plan_update(
    running: &str,
    latest: &str,
    method: InstallMethod,
    target: Option<&'static str>,
) -> UpdatePlan {
    if !is_newer(latest, running) {
        return UpdatePlan::UpToDate;
    }
    match method {
        InstallMethod::Npm | InstallMethod::Bun | InstallMethod::Pip => {
            UpdatePlan::PackageManager(method)
        }
        InstallMethod::Curl | InstallMethod::Other => match target {
            Some(target) => UpdatePlan::ReplaceBinary { target },
            None => UpdatePlan::Manual,
        },
    }
}

/// The command lines that reinstall through an install method's package
/// manager, tried in order while a program is missing. Pip without a known
/// Python tries `pip` then `pip3`: the same installer under either name. With
/// the launcher's Python, pip runs through that interpreter, so the update
/// lands in the environment hoocode runs from; pipx and uv tool envs are
/// upgraded by their own tool. Empty when the method has no package manager.
pub(crate) fn package_manager_commands(
    method: InstallMethod,
    context: &ManagerContext,
) -> Vec<Vec<String>> {
    let line = |words: &[&str]| -> Vec<String> { words.iter().map(|w| w.to_string()).collect() };
    let package = if context.npm_scoped {
        "@kolisachint/hoocode@latest"
    } else {
        "hoocode@latest"
    };
    match method {
        // npm is `npm.cmd` on Windows, which `Command` does not find by bare name.
        InstallMethod::Npm => vec![line(&[npm_program(), "install", "-g", package])],
        InstallMethod::Bun => vec![line(&["bun", "add", "-g", package])],
        InstallMethod::Pip => match context.python.as_deref() {
            Some(python) => match python_tool(python) {
                PythonTool::Pipx => vec![line(&["pipx", "upgrade", "hoocode"])],
                PythonTool::UvTool => vec![line(&["uv", "tool", "upgrade", "hoocode"])],
                PythonTool::Pip => {
                    let mut words = vec![python.display().to_string()];
                    words.extend(line(&["-m", "pip", "install", "-U", "hoocode"]));
                    vec![words]
                }
            },
            None => vec![
                line(&["pip", "install", "-U", "hoocode"]),
                line(&["pip3", "install", "-U", "hoocode"]),
            ],
        },
        InstallMethod::Curl | InstallMethod::Other => Vec::new(),
    }
}

/// `npm`, or `npm.cmd` on Windows.
fn npm_program() -> &'static str {
    if cfg!(windows) {
        "npm.cmd"
    } else {
        "npm"
    }
}

/// A plain-words hint for a package manager failure the user can fix.
pub(crate) fn package_manager_hint(output: &str) -> Option<&'static str> {
    if output.contains("externally-managed-environment") {
        Some(
            "This Python refuses pip installs (it is managed by the system or Homebrew). \
             Install hoocode with pipx instead: pipx install hoocode",
        )
    } else if output.contains("EACCES") {
        Some(
            "npm's global folder is not writable by you. \
             Run the update command yourself with the rights that folder needs.",
        )
    } else {
        None
    }
}

/// Why a download failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FetchError {
    /// The server answered with this HTTP status.
    Status(u16),
    /// No answer: offline, DNS, TLS or the timeout.
    Network,
}

/// One GET body. `DOWNLOAD_TIMEOUT` covers a whole archive, not just the
/// first byte.
async fn fetch_bytes(url: &str) -> Result<Vec<u8>, FetchError> {
    let client = hoocode_ai_util::tls::http_client_builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|_| FetchError::Network)?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|_| FetchError::Network)?;
    if !response.status().is_success() {
        return Err(FetchError::Status(response.status().as_u16()));
    }
    response
        .bytes()
        .await
        .map(|body| body.to_vec())
        .map_err(|_| FetchError::Network)
}

/// [`fetch_bytes`] driven to completion, with a failure in plain words. A 404
/// right after a release means its files are still being uploaded: the npm
/// registry can name a version a few minutes before GitHub serves its archives.
fn download(url: &str, what: &str, version: &str) -> Result<Vec<u8>, String> {
    match block_on_fetch(async { Some(fetch_bytes(url).await) }) {
        Some(Ok(bytes)) => Ok(bytes),
        Some(Err(FetchError::Status(404))) => Err(format!(
            "the v{version} release has no {what} yet: its files may still be uploading. Try again in a few minutes."
        )),
        Some(Err(FetchError::Status(code))) => {
            Err(format!("could not download {what}: the server answered {code}."))
        }
        Some(Err(FetchError::Network)) | None => {
            Err(format!("could not download {what}: are you online?"))
        }
    }
}

/// Drive an async fetch to completion. The CLI has no runtime, and `/update`
/// runs [`perform_update`] on a worker thread; when the caller does sit inside
/// a runtime, the bridge moves the work to its own thread, so blocking stays
/// safe. A panic in the fetch reads as `None`.
fn block_on_fetch<T>(fetch: impl std::future::Future<Output = Option<T>> + Send) -> Option<T>
where
    T: Send,
{
    hoocode_runtime::block_on_isolated(fetch).ok().flatten()
}

/// Match `data` against the release's `SHA256SUMS` text for `asset`, the way
/// `install.sh` checks the same file.
pub fn verify_sha256(data: &[u8], sums: &str, asset: &str) -> Result<(), String> {
    let want = sums
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let hash = words.next()?;
            let name = words.next()?.trim_start_matches('*');
            (name == asset || name.ends_with(&format!("/{asset}"))).then_some(hash)
        })
        .next()
        .ok_or_else(|| {
            format!("{asset} is not listed in the release SHA256SUMS. Refusing to install.")
        })?;
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest as _;
    hasher.update(data);
    let got: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if got.eq_ignore_ascii_case(want) {
        Ok(())
    } else {
        Err(format!(
            "checksum mismatch for {asset}.\n    expected {want}\n    actual   {got}\n    Refusing to install."
        ))
    }
}

/// The `hoocode-{target}/hoocode` entry of a release archive. Only that entry
/// is read into memory, so a hostile path elsewhere in the tar cannot escape.
pub fn extract_binary_from_archive(archive: &[u8], target: &str) -> Result<Vec<u8>, String> {
    let asset = release_asset_name(target);
    let member = format!("hoocode-{target}/hoocode");
    let gz = flate2::read::GzDecoder::new(archive);
    let mut tar = tar::Archive::new(gz);
    let entries = tar
        .entries()
        .map_err(|error| format!("bad archive {asset}: {error}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("bad archive {asset}: {error}"))?;
        let path = entry
            .path()
            .map_err(|error| format!("bad archive {asset}: {error}"))?;
        if path.to_string_lossy() == member {
            let mut bytes = Vec::new();
            entry
                .read_to_end(&mut bytes)
                .map_err(|error| format!("bad archive {asset}: {error}"))?;
            if bytes.is_empty() {
                return Err(format!("bad archive {asset}: {member} is empty."));
            }
            return Ok(bytes);
        }
    }
    Err(format!("the archive did not contain {member}."))
}

/// The real file behind an executable path: the Linux ` (deleted)` marker
/// dropped and symlinks resolved. macOS reports the path the binary was
/// started by, so a run through the `hoo` link names the link: replacing that
/// path would swap the link for a copy and leave `hoocode` on the old release.
/// A path that cannot be resolved is used as it is.
pub(crate) fn real_binary_path(exe: &Path) -> PathBuf {
    let cleaned = strip_deleted_suffix(exe);
    std::fs::canonicalize(&cleaned).unwrap_or(cleaned)
}

/// Atomically swap the running binary for `new_bytes`: write beside it, check
/// the copy starts and reports `version` (`install.sh` runs it before
/// replacing anything), then rename over the old binary. A hoocode already
/// running from that path keeps working; this process still runs the old code
/// until it restarts.
pub fn replace_current_binary(new_bytes: &[u8], version: &str) -> Result<PathBuf, String> {
    let exe = running_exe_path().ok_or_else(|| "could not find the running binary.".to_string())?;
    replace_binary_at(&exe, new_bytes, Some(version))
}

/// [`replace_current_binary`] for an explicit path, so tests cover it without
/// touching the test runner's own binary. `version`, when given, must appear
/// in the new binary's `--version` output.
pub(crate) fn replace_binary_at(
    exe: &Path,
    new_bytes: &[u8],
    version: Option<&str>,
) -> Result<PathBuf, String> {
    // Resolve to the real file. `current_exe()` can carry the Linux
    // ` (deleted)` marker (the binary was replaced under a running process) or,
    // on macOS, name the `hoo` link it was started through.
    let exe = real_binary_path(exe);
    let dir = exe
        .parent()
        .ok_or_else(|| "could not find the install directory.".to_string())?;
    // A name of our own per process: two updates at once (two sessions, or a
    // session and `install.sh`) never write into each other's file.
    let tmp = dir.join(format!(
        ".hoocode.new.{}{}",
        std::process::id(),
        std::env::consts::EXE_SUFFIX
    ));
    if let Err(error) = write_new_binary(&tmp, new_bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(write_error(dir, &error));
    }
    if let Err(error) = check_new_binary(&tmp, version) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = swap_into_place(&tmp, &exe, cfg!(windows)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {error}", exe.display()));
    }
    sync_dir(dir);
    // Clean up after earlier buggy updates that wrote a sibling file literally
    // named `hoocode (deleted)` (see `running_exe_path`). It is never executed
    // (the `hoo`/`hoocode` links point at the real binary), so removing it
    // only reclaims ~45MB and avoids confusion on the next update.
    let mut stale_name = exe.as_os_str().to_owned();
    stale_name.push(" (deleted)");
    let _ = std::fs::remove_file(PathBuf::from(stale_name));
    Ok(exe)
}

/// Write the new binary in full and flush it to disk before it is renamed
/// into place, so a crash or power loss never leaves a short file as `hoocode`.
fn write_new_binary(tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // A leftover from a crashed run of this same process id.
    let _ = std::fs::remove_file(tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o755);
    }
    let mut file = options.open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        // `mode` above is filtered by the umask.
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// The failure to write beside the binary, in plain words.
fn write_error(dir: &Path, error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        format!(
            "{} is not writable by you, so hoocode cannot replace itself there. \
             Run `sudo hoocode update` if you installed it there as an administrator.",
            dir.display()
        )
    } else {
        format!("could not write the new binary: {error}")
    }
}

/// Run the new binary's `--version` before anything is replaced: it must start
/// and, when `version` is given, report that version.
fn check_new_binary(tmp: &Path, version: Option<&str>) -> Result<(), String> {
    let run = run_captured(
        &tmp.as_os_str().to_owned(),
        &[std::ffi::OsString::from("--version")],
        VERSION_CHECK_TIMEOUT,
    );
    let output = match run {
        Ok(output) if output.success => output,
        _ => return Err("the downloaded binary does not run on this machine.".to_string()),
    };
    if let Some(want) = version {
        // `--version` prints the bare version, on stdout or stderr.
        let text = format!(
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let want = want.trim().trim_start_matches('v');
        if !text
            .split_whitespace()
            .any(|word| word.trim_start_matches('v') == want)
        {
            return Err(format!(
                "the downloaded binary reports {:?}, not {want}. Refusing to install.",
                text.trim()
            ));
        }
    }
    Ok(())
}

/// Rename `tmp` over `exe`. A running binary cannot be overwritten on Windows
/// but can be renamed, so there (`move_aside`) the old file moves to
/// `<exe>.old` first and comes back if the new one cannot take its place; the
/// `.old` file goes on the next update. Elsewhere one rename is atomic.
pub(crate) fn swap_into_place(tmp: &Path, exe: &Path, move_aside: bool) -> std::io::Result<()> {
    if !move_aside {
        return std::fs::rename(tmp, exe);
    }
    let mut aside = exe.as_os_str().to_owned();
    aside.push(".old");
    let aside = PathBuf::from(aside);
    let _ = std::fs::remove_file(&aside);
    let moved = exe.exists();
    if moved {
        std::fs::rename(exe, &aside)?;
    }
    if let Err(error) = std::fs::rename(tmp, exe) {
        if moved {
            let _ = std::fs::rename(&aside, exe);
        }
        return Err(error);
    }
    Ok(())
}

/// Flush the directory entry of a rename, where the platform allows it.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(dir) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Point the `hoo` alias beside a curl install's `hoocode` back at it. An
/// earlier macOS update started through `hoo` replaced that link with a copy
/// of the binary, which then stayed on its release while `hoocode` moved on.
/// `install.sh` links `hoo` the same way (`ln -sf hoocode hoo`). Only a
/// regular file is replaced; a link, or no `hoo` at all, is left as it is.
#[cfg(unix)]
pub(crate) fn relink_alias(exe: &Path) -> bool {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else {
        return false;
    };
    if name != "hoocode" {
        return false;
    }
    let alias = dir.join("hoo");
    let is_file = std::fs::symlink_metadata(&alias)
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false);
    if !is_file {
        return false;
    }
    let tmp = dir.join(format!(".hoo.new.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    if std::os::unix::fs::symlink("hoocode", &tmp).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, &alias).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// A finished child process.
pub(crate) struct Captured {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Run `program` with `args`, its output captured and stdin closed, so it can
/// never read keys meant for the TUI or wait on a prompt. A run past `timeout`
/// is killed and reads as `TimedOut`. The output pipes are drained on their
/// own threads so a chatty child never blocks on a full pipe.
pub(crate) fn run_captured(
    program: &std::ffi::OsString,
    args: &[std::ffi::OsString],
    timeout: Duration,
) -> std::io::Result<Captured> {
    use std::process::Stdio;
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>, name: &str| {
        hoocode_runtime::spawn_named_thread(name, move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        "hoocode-update-out",
    )?;
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        "hoocode-update-err",
    )?;
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            // The drain threads end once every holder of the pipes exits; a
            // grandchild may hold them longer, so they are not waited for.
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("stopped after {} seconds", timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    Ok(Captured {
        success: status.success(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Reinstall through the package manager that installed hoocode. `Ok` is the
/// tail of its output; the new binary runs on restart.
pub fn run_package_manager_update(method: InstallMethod) -> Result<String, String> {
    let context = running_exe_path()
        .map(|exe| manager_context(&exe))
        .unwrap_or_default();
    run_package_manager_in(method, &context)
}

/// [`run_package_manager_update`] in an explicit context.
pub(crate) fn run_package_manager_in(
    method: InstallMethod,
    context: &ManagerContext,
) -> Result<String, String> {
    let commands = package_manager_commands(method, context);
    if commands.is_empty() {
        return Err("this install has no package manager to update through.".to_string());
    }
    let mut missing = String::new();
    for words in &commands {
        let Some((program, args)) = words.split_first() else {
            continue;
        };
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        match run_captured(&program.into(), &args, PACKAGE_MANAGER_TIMEOUT) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing = format!("{program}: {error}");
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                return Err(format!(
                    "`{}` did not finish ({error}). Run it yourself to see what it waits on.",
                    words.join(" ")
                ))
            }
            Err(error) => return Err(format!("could not start {program}: {error}")),
            Ok(output) => {
                let tail = command_output_tail(&output.stdout, &output.stderr);
                if output.success {
                    return Ok(tail);
                }
                let whole = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let hint = package_manager_hint(&whole)
                    .map(|hint| format!("\n{hint}"))
                    .unwrap_or_default();
                return Err(format!("{program} failed:\n{tail}{hint}"));
            }
        }
    }
    let programs: Vec<&str> = commands
        .iter()
        .filter_map(|words| words.first().map(String::as_str))
        .collect();
    Err(format!(
        "could not start {}: {missing}",
        programs.join(" or ")
    ))
}

/// The last lines of a child process's output, for the update report.
fn command_output_tail(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(stdout).into_owned();
    let stderr = String::from_utf8_lossy(stderr);
    if !stderr.trim().is_empty() {
        if !text.trim().is_empty() {
            text.push('\n');
        }
        text.push_str(stderr.trim());
    }
    let lines: Vec<&str> = text.lines().collect();
    let tail = if lines.len() > 8 {
        &lines[lines.len() - 8..]
    } else {
        &lines[..]
    };
    tail.join("\n").trim().to_string()
}

/// Download `version`'s archive for `target`, check it against the release's
/// `SHA256SUMS`, and swap it over the running binary. Returns the path
/// installed to.
fn replace_with_release(version: &str, target: &str) -> Result<PathBuf, String> {
    let asset = release_asset_name(target);
    let archive = download(&release_asset_url(version, target), &asset, version)?;
    let sums = download(&release_sums_url(version), "SHA256SUMS", version)?;
    let sums = String::from_utf8(sums)
        .map_err(|_| "the release SHA256SUMS is not valid text.".to_string())?;
    verify_sha256(&archive, &sums, &asset)?;
    let bytes = extract_binary_from_archive(&archive, target)?;
    replace_current_binary(&bytes, version)
}

/// Remember `latest` in `version-check.json` without moving the check clock.
fn record_latest_seen(latest: &str) {
    let checked_at = read_state(&state_path()).checked_at;
    write_state(
        &state_path(),
        &CheckState {
            checked_at,
            latest: Some(latest.to_string()),
        },
    );
}

/// What an update did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// Nothing was installed: the message to show (up to date, or what
    /// `--check` found).
    Message(String),
    /// A newer release is installed. `restart` is the program that runs it,
    /// already checked to start and report `version`; `None` when no such
    /// program was found (the user restarts by hand).
    Installed {
        report: String,
        version: String,
        restart: Option<PathBuf>,
    },
}

/// Check for a newer release and install it: the download, or the package
/// manager that installed hoocode. `Err` is why it failed.
pub fn install_update() -> Result<UpdateOutcome, String> {
    if hoocode_code_paths::is_offline_mode() {
        return Err("offline mode is on (HOOCODE_OFFLINE=1): unset it to update.".to_string());
    }
    let running = hoocode_code_paths::VERSION.to_string();
    let latest = block_on_fetch(fetch_latest())
        .ok_or_else(|| "could not check for updates: are you online?".to_string())?;
    let method = current_install_method().unwrap_or(InstallMethod::Other);
    match plan_update(&running, &latest, method, current_target()) {
        UpdatePlan::UpToDate => Ok(UpdateOutcome::Message(format!(
            "hoocode is up to date ({running})."
        ))),
        UpdatePlan::Manual => Err(format!(
            "hoocode {latest} is available (you have {running}), but there is no prebuilt binary for this platform yet."
        )),
        UpdatePlan::PackageManager(_) => {
            let tail = run_package_manager_update(method)?;
            record_latest_seen(&latest);
            let report = if tail.is_empty() {
                format!("Updated hoocode {running} → {latest}.")
            } else {
                format!("Updated hoocode {running} → {latest}:\n{tail}")
            };
            Ok(UpdateOutcome::Installed {
                report,
                restart: launcher_reporting(&latest),
                version: latest,
            })
        }
        UpdatePlan::ReplaceBinary { target } => {
            let path = replace_with_release(&latest, target)?;
            #[cfg(unix)]
            if method == InstallMethod::Curl {
                relink_alias(&path);
            }
            record_latest_seen(&latest);
            Ok(UpdateOutcome::Installed {
                report: format!("Updated hoocode {running} → {latest} ({}).", path.display()),
                // `replace_binary_at` already ran it and read its version.
                restart: cfg!(unix).then_some(path),
                version: latest,
            })
        }
    }
}

/// `hoocode update` from the shell: install, then ask for a restart. `Ok` is
/// what to print; `Err` is why the update failed.
pub fn perform_update() -> Result<String, String> {
    Ok(match install_update()? {
        UpdateOutcome::Message(message) => message,
        UpdateOutcome::Installed { report, .. } => {
            format!("{report}\nRestart hoocode to run the new binary.")
        }
    })
}

/// After a package manager update: the `hoocode` that a shell would start
/// now (the first one on `PATH`), when it starts and reports `version`. The
/// npm and pip launchers live there and pick the new binary; a different
/// install earlier on `PATH`, or a launcher that still runs the old release,
/// gives `None`.
fn launcher_reporting(version: &str) -> Option<PathBuf> {
    launcher_reporting_in(&std::env::var_os("PATH")?, version)
}

fn launcher_reporting_in(path: &std::ffi::OsStr, version: &str) -> Option<PathBuf> {
    if !cfg!(unix) {
        return None;
    }
    let program = first_executable(std::env::split_paths(path), "hoocode")?;
    check_new_binary(&program, Some(version)).ok()?;
    Some(program)
}

/// The first `name` in `dirs` that is an executable file.
fn first_executable(dirs: impl IntoIterator<Item = PathBuf>, name: &str) -> Option<PathBuf> {
    dirs.into_iter()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

/// A restart into a newly installed release: `/update` asks for it once the
/// session is idle, and the binary's `main` carries it out after the whole
/// shutdown (terminal restored, session flushed and released, subagents
/// gone), so nothing of the old process is left to hold a lock or the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restart {
    /// The new release's program, checked to start and report `version`.
    pub program: PathBuf,
    /// The session to open again; `None` for a session that is not saved
    /// (it had nothing in it, or the restart would not have been asked).
    pub session_file: Option<PathBuf>,
    pub version: String,
}

static RESTART: std::sync::Mutex<Option<Restart>> = std::sync::Mutex::new(None);

/// Ask `main` to restart into `restart` when the interactive mode ends.
pub fn request_restart(restart: Restart) {
    *RESTART.lock().unwrap_or_else(|e| e.into_inner()) = Some(restart);
}

/// The restart asked for, if any; taking it clears it.
pub fn take_restart() -> Option<Restart> {
    RESTART.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// The arguments the new program starts with: `args` (the original flags,
/// without the run's own message and session choice), then `--session
/// <file>` when the session was written to disk. A session file that does
/// not exist yet held nothing, and the new program starts a fresh one.
pub fn restart_args(restart: &Restart, args: &[String]) -> Vec<std::ffi::OsString> {
    let mut all: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    if let Some(file) = restart.session_file.as_ref().filter(|f| f.is_file()) {
        all.push("--session".into());
        all.push(file.into());
    }
    all
}

/// Replace this process with `restart.program` and [`restart_args`]. The
/// process keeps its pid, terminal, working directory and environment, so
/// job control and the shell see one program, and no parent stays behind
/// holding memory. Returns only when the exec failed, with the error.
#[cfg(unix)]
pub fn exec_restart(restart: &Restart, args: &[String]) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    std::process::Command::new(&restart.program)
        .args(restart_args(restart, args))
        .exec()
}

/// What to tell the user when the restart could not start: the release is
/// installed, and how to open the session again by hand.
pub fn restart_failed_message(restart: &Restart, error: &std::io::Error) -> String {
    let mut message = format!(
        "hoocode {} is installed, but it did not start: {error}",
        restart.version
    );
    if let Some(file) = restart.session_file.as_ref().filter(|f| f.is_file()) {
        message.push_str(&format!(
            "\nOpen this session again with:\n  hoocode --session {}",
            file.display()
        ));
    }
    message
}

/// The `--check` report: whether a newer release exists. `Ok` is what to
/// print; `Err` is why the check failed.
pub fn check_update_message() -> Result<String, String> {
    if hoocode_code_paths::is_offline_mode() {
        return Err(
            "offline mode is on (HOOCODE_OFFLINE=1): unset it to check for updates.".to_string(),
        );
    }
    let running = hoocode_code_paths::VERSION.to_string();
    let latest = block_on_fetch(fetch_latest())
        .ok_or_else(|| "could not check for updates: are you online?".to_string())?;
    match available_update(Some(latest.as_str()), &running, current_update_command()) {
        Some(update) => {
            let (title, body) = notice_text(&update);
            let mut message = title;
            for line in body {
                message.push('\n');
                message.push_str(&line);
            }
            Ok(message)
        }
        None => Ok(format!("hoocode is up to date ({running}).")),
    }
}

/// The output of `hoocode update`.
pub fn update_message(command: Option<&str>) -> String {
    match command {
        Some(command) => format!("To update hoocode, run:\n  {command}\n"),
        None => "hoocode cannot tell how it was installed, so it has no update command.\n\
                 Update it with the tool you installed it with.\n"
            .to_string(),
    }
}

const UPDATE_USAGE: &str = "Usage: hoocode update [--check] [--help]

Update hoocode to the latest release.

  (no flag)      Check for a newer release and install it
  --check        Only check; print whether an update is available
  --help, -h     Show this usage
";

/// `hoocode update [--check] [--help]`. With no flag it checks for a newer
/// release and installs it: exit 0 prints what changed, exit 1 prints
/// `Error: ...`. `--check` only reports. `--help` (or `-h`) prints the usage
/// and exits 0. Anything else is exit 2.
pub fn run_update_command(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        let _ = out.write_all(UPDATE_USAGE.as_bytes());
        return 0;
    }
    if let Some(unknown) = args.iter().find(|arg| arg.as_str() != "--check") {
        let _ = write!(err, "Error: Unknown option: {unknown}\n\n{UPDATE_USAGE}");
        return 2;
    }
    let result = if args.iter().any(|arg| arg == "--check") {
        check_update_message()
    } else {
        perform_update()
    };
    match result {
        Ok(message) => {
            let _ = writeln!(out, "{message}");
            0
        }
        Err(error) => {
            let _ = writeln!(err, "Error: {error}");
            1
        }
    }
}

/// `<agent dir>/version-check.json`.
pub fn state_path() -> PathBuf {
    hoocode_code_paths::agent_dir().join(STATE_FILE)
}

/// The state at `path`; a missing or unreadable file is an empty state.
pub fn read_state(path: &Path) -> CheckState {
    std::fs::read_to_string(path)
        .map(|text| parse_state(&text))
        .unwrap_or_default()
}

/// Writes the state at `path`. Failures are ignored: the check is best effort.
pub fn write_state(path: &Path, state: &CheckState) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, render_state(state));
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The registry's latest version, or `None` on any error or timeout.
async fn fetch_latest() -> Option<String> {
    let client = hoocode_ai_util::tls::http_client_builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .ok()?;
    let response = client.get(REGISTRY_LATEST_URL).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    parse_registry_latest(&response.text().await.ok()?)
}

/// Starts the startup check on `handle` when `enabled` (see [`check_enabled`]).
/// Returns the receiver the TUI polls; it gets one message only when a newer release
/// is known. Nothing blocks: the request runs as a task on `handle`.
pub fn start_startup_check(
    handle: &tokio::runtime::Handle,
    running: &str,
    enabled: bool,
) -> Option<Receiver<UpdateAvailable>> {
    if !enabled {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    let running = running.to_string();
    handle.spawn(async move {
        let path = state_path();
        let mut state = read_state(&path);
        let now = now_secs();
        if check_due(state.checked_at, now) {
            // Recorded before the request, so a slow or failed check still counts for today.
            state.checked_at = Some(now);
            write_state(&path, &state);
            if let Some(latest) = fetch_latest().await {
                state.latest = Some(latest);
                write_state(&path, &state);
            }
        }
        let update = available_update(state.latest.as_deref(), &running, current_update_command());
        if let Some(update) = update {
            let _ = tx.send(update);
        }
    });
    Some(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_prefixed_and_suffixed_versions() {
        assert_eq!(parse_version("0.1.17"), Some([0, 1, 17]));
        assert_eq!(parse_version(" v1.2.3\n"), Some([1, 2, 3]));
        assert_eq!(parse_version("1.2.3-beta.1"), Some([1, 2, 3]));
        assert_eq!(parse_version("1.2.3+build7"), Some([1, 2, 3]));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("latest"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn compares_numerically_not_as_text() {
        assert!(is_newer("0.1.18", "0.1.17"));
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.1.17", "0.1.17"));
        assert!(!is_newer("0.1.16", "0.1.17"));
        assert!(!is_newer("1.0.0-beta", "1.0.0"));
        assert!(!is_newer("garbage", "0.1.17"));
        assert!(!is_newer("0.1.18", "garbage"));
    }

    #[test]
    fn a_release_is_newer_than_its_own_prerelease() {
        assert!(is_newer("1.0.0", "1.0.0-beta.1"), "running a pre-release");
        assert!(is_newer("v1.0.0", "1.0.0-rc.2"));
        assert!(!is_newer("1.0.0-beta.2", "1.0.0"), "a pre-release is older");
        assert!(
            !is_newer("1.0.0", "1.0.0+build.5"),
            "build metadata is not a pre-release"
        );
        assert!(is_newer("1.0.1-rc.1", "1.0.0"));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_npm_bin_resolves_to_its_package() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir
            .path()
            .join("lib/node_modules/@kolisachint/hoocode-linux-x64/bin");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("hoocode"), "").unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(real.join("hoocode"), bin.join("hoocode")).unwrap();
        let curl = dir.path().join(".hoocode/bin");

        assert_eq!(
            install_method(&bin.join("hoocode"), &curl),
            InstallMethod::Other,
            "the unresolved link is not under node_modules"
        );
        assert_eq!(
            install_method_resolved(&bin.join("hoocode"), &curl),
            InstallMethod::Npm
        );
        assert_eq!(
            install_method_resolved(Path::new("/no/such/hoocode"), &curl),
            InstallMethod::Other,
            "an unresolvable path falls back to the plain check"
        );
    }

    #[test]
    fn gate_needs_interactive_online_and_setting() {
        assert!(check_enabled(true, false, true));
        assert!(!check_enabled(false, false, true), "print, json and rpc");
        assert!(!check_enabled(true, true, true), "offline");
        assert!(!check_enabled(true, false, false), "checkForUpdates: false");
    }

    #[test]
    fn check_is_due_once_a_day() {
        let now = 1_000_000;
        assert!(check_due(None, now));
        assert!(!check_due(Some(now - 60), now));
        assert!(!check_due(Some(now - CHECK_INTERVAL_SECS + 1), now));
        assert!(check_due(Some(now - CHECK_INTERVAL_SECS), now));
        assert!(
            check_due(Some(now + 5_000), now),
            "a future time counts as due"
        );
    }

    #[test]
    fn state_round_trips_and_tolerates_garbage() {
        let state = CheckState {
            checked_at: Some(42),
            latest: Some("0.1.18".into()),
        };
        assert_eq!(parse_state(&render_state(&state)), state);
        assert_eq!(parse_state("not json"), CheckState::default());
        assert_eq!(parse_state("{}"), CheckState::default());
    }

    #[test]
    fn registry_document_gives_its_version() {
        assert_eq!(
            parse_registry_latest(r#"{"name":"@kolisachint/hoocode","version":"0.1.18"}"#),
            Some("0.1.18".into())
        );
        assert_eq!(parse_registry_latest(r#"{"version":"soon"}"#), None);
        assert_eq!(parse_registry_latest(r#"{"error":"Not found"}"#), None);
        assert_eq!(parse_registry_latest("<html>"), None);
    }

    #[test]
    fn install_method_comes_from_the_path() {
        let curl = Path::new("/home/u/.hoocode/bin");
        assert_eq!(
            install_method(Path::new("/home/u/.hoocode/bin/hoocode"), curl),
            InstallMethod::Curl
        );
        assert_eq!(
            install_method(
                Path::new("/usr/lib/node_modules/@kolisachint/hoocode-linux-x64/bin/hoocode"),
                curl
            ),
            InstallMethod::Npm
        );
        assert_eq!(
            install_method(
                Path::new(
                    "/home/u/.bun/install/global/node_modules/@kolisachint/hoocode/bin/hoocode"
                ),
                curl
            ),
            InstallMethod::Bun
        );
        assert_eq!(
            install_method(
                Path::new("/home/u/.cache/hoocode/0.2.56/x86_64-unknown-linux-musl/hoocode"),
                curl
            ),
            InstallMethod::Pip
        );
        assert_eq!(
            install_method(Path::new("/home/u/.cache/hoocode/hoocode"), curl),
            InstallMethod::Other
        );
        assert_eq!(
            install_method(Path::new("/usr/local/bin/hoocode"), curl),
            InstallMethod::Other
        );
    }

    #[test]
    fn each_install_method_has_its_command() {
        assert_eq!(
            update_command(InstallMethod::Curl),
            Some(CURL_UPDATE_COMMAND)
        );
        assert_eq!(update_command(InstallMethod::Npm), Some(NPM_UPDATE_COMMAND));
        assert_eq!(update_command(InstallMethod::Bun), Some(BUN_UPDATE_COMMAND));
        assert_eq!(update_command(InstallMethod::Pip), Some(PIP_UPDATE_COMMAND));
        assert_eq!(update_command(InstallMethod::Other), None);
        assert!(CURL_UPDATE_COMMAND.ends_with("kolisachint.github.io/hoocode/install.sh | sh"));
    }

    #[test]
    fn update_message_prints_the_command_or_says_none_is_known() {
        assert_eq!(
            update_message(Some(NPM_UPDATE_COMMAND)),
            format!("To update hoocode, run:\n  {NPM_UPDATE_COMMAND}\n")
        );
        assert!(update_message(None).contains("tool you installed it with"));
    }

    /// `HOOCODE_OFFLINE=1` for one test, restored afterwards. The offline
    /// checks run before any network, so these paths need no mocks.
    struct EnvGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn update_reports_offline_without_touching_the_network() {
        let _offline = EnvGuard::set("HOOCODE_OFFLINE", "1");
        for args in [&[][..], &["--check".to_string()][..]] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(run_update_command(args, &mut out, &mut err), 1);
            assert!(out.is_empty());
            let text = String::from_utf8(err).unwrap();
            assert!(text.contains("offline mode"), "{text}");
        }
    }

    #[test]
    fn release_download_urls_follow_the_github_layout() {
        assert_eq!(
            release_asset_name("x86_64-unknown-linux-musl"),
            "hoocode-x86_64-unknown-linux-musl.tar.gz"
        );
        assert_eq!(
            release_asset_url("0.2.56", "aarch64-apple-darwin"),
            "https://github.com/kolisachint/hoocode/releases/download/v0.2.56/hoocode-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            release_asset_url("v0.2.56", "aarch64-apple-darwin"),
            release_asset_url("0.2.56", "aarch64-apple-darwin")
        );
        assert_eq!(
            release_sums_url("0.2.56"),
            "https://github.com/kolisachint/hoocode/releases/download/v0.2.56/SHA256SUMS"
        );
        if let Some(target) = current_target() {
            assert!(KNOWN_TARGETS.contains(&target), "{target}");
        }
    }

    #[test]
    fn update_plan_picks_the_mechanism() {
        // Same or newer: nothing to do, whatever the method.
        for method in [
            InstallMethod::Curl,
            InstallMethod::Npm,
            InstallMethod::Bun,
            InstallMethod::Pip,
            InstallMethod::Other,
        ] {
            assert_eq!(
                plan_update("0.2.56", "0.2.56", method, Some("t")),
                UpdatePlan::UpToDate
            );
            assert_eq!(
                plan_update("0.2.57", "0.2.56", method, Some("t")),
                UpdatePlan::UpToDate
            );
        }
        // Curl and direct installs swap the binary; without a prebuilt
        // binary only words are offered.
        assert_eq!(
            plan_update("0.2.55", "0.2.56", InstallMethod::Curl, Some("t")),
            UpdatePlan::ReplaceBinary { target: "t" }
        );
        assert_eq!(
            plan_update("0.2.55", "0.2.56", InstallMethod::Other, Some("t")),
            UpdatePlan::ReplaceBinary { target: "t" }
        );
        assert_eq!(
            plan_update("0.2.55", "0.2.56", InstallMethod::Curl, None),
            UpdatePlan::Manual
        );
        assert_eq!(
            plan_update("0.2.55", "0.2.56", InstallMethod::Other, None),
            UpdatePlan::Manual
        );
        // Package managers reinstall through themselves.
        for method in [InstallMethod::Npm, InstallMethod::Bun, InstallMethod::Pip] {
            assert_eq!(
                plan_update("0.2.55", "0.2.56", method, Some("t")),
                UpdatePlan::PackageManager(method)
            );
        }
    }

    #[test]
    fn each_package_manager_has_its_command() {
        let plain = ManagerContext::default();
        let words = |line: &[&str]| -> Vec<String> { line.iter().map(|w| w.to_string()).collect() };
        assert_eq!(
            package_manager_commands(InstallMethod::Npm, &plain),
            vec![words(&[npm_program(), "install", "-g", "hoocode@latest"])]
        );
        assert_eq!(
            package_manager_commands(InstallMethod::Bun, &plain),
            vec![words(&["bun", "add", "-g", "hoocode@latest"])]
        );
        assert_eq!(
            package_manager_commands(InstallMethod::Pip, &plain),
            vec![
                words(&["pip", "install", "-U", "hoocode"]),
                words(&["pip3", "install", "-U", "hoocode"])
            ]
        );
        assert!(package_manager_commands(InstallMethod::Curl, &plain).is_empty());
        assert!(package_manager_commands(InstallMethod::Other, &plain).is_empty());
        // Nothing to spawn without a manager.
        assert!(run_package_manager_in(InstallMethod::Curl, &plain)
            .unwrap_err()
            .contains("no package manager"));
    }

    #[test]
    fn a_scoped_install_updates_its_own_package() {
        let scoped = ManagerContext {
            npm_scoped: true,
            python: None,
        };
        assert_eq!(
            package_manager_commands(InstallMethod::Npm, &scoped)[0][3],
            "@kolisachint/hoocode@latest"
        );
        assert_eq!(
            package_manager_commands(InstallMethod::Bun, &scoped)[0][3],
            "@kolisachint/hoocode@latest"
        );
        assert_eq!(
            update_command_in(InstallMethod::Npm, &scoped),
            Some(NPM_SCOPED_UPDATE_COMMAND)
        );
        assert_eq!(
            update_command_in(InstallMethod::Bun, &scoped),
            Some(BUN_SCOPED_UPDATE_COMMAND)
        );
        assert_eq!(
            update_command_in(InstallMethod::Npm, &ManagerContext::default()),
            Some(NPM_UPDATE_COMMAND)
        );
    }

    #[test]
    fn the_npm_package_comes_from_the_path() {
        let none = |_: &Path| false;
        // npm nests the platform package under the installed one.
        assert!(!npm_package_is_scoped(
            Path::new("/opt/homebrew/lib/node_modules/hoocode/node_modules/@kolisachint/hoocode-darwin-arm64/bin/hoocode"),
            &none
        ));
        assert!(npm_package_is_scoped(
            Path::new("/usr/lib/node_modules/@kolisachint/hoocode/node_modules/@kolisachint/hoocode-linux-x64/bin/hoocode"),
            &none
        ));
        // bun hoists it: the package beside it tells.
        let hoisted = Path::new(
            "/home/u/.bun/install/global/node_modules/@kolisachint/hoocode-linux-x64/bin/hoocode",
        );
        let scoped_only = |path: &Path| path.ends_with("@kolisachint/hoocode/package.json");
        assert!(npm_package_is_scoped(hoisted, &scoped_only));
        let both = |path: &Path| path.ends_with("package.json");
        assert!(
            !npm_package_is_scoped(hoisted, &both),
            "plain wins when both are there"
        );
        assert!(!npm_package_is_scoped(hoisted, &none));
        assert!(!npm_package_is_scoped(
            Path::new("/home/u/.hoocode/bin/hoocode"),
            &none
        ));
    }

    #[test]
    fn pip_updates_through_the_launchers_python() {
        let with = |python: &str| ManagerContext {
            npm_scoped: false,
            python: Some(PathBuf::from(python)),
        };
        let words = |line: &[&str]| -> Vec<String> { line.iter().map(|w| w.to_string()).collect() };
        // pipx and uv keep hoocode in their own env: `pip install -U` never reaches it.
        let pipx = with("/Users/s/.local/pipx/venvs/hoocode/bin/python");
        assert_eq!(
            package_manager_commands(InstallMethod::Pip, &pipx),
            vec![words(&["pipx", "upgrade", "hoocode"])]
        );
        assert_eq!(
            update_command_in(InstallMethod::Pip, &pipx),
            Some(PIPX_UPDATE_COMMAND)
        );
        let pipx_xdg = with("/home/s/.local/share/pipx/venvs/hoocode/bin/python3");
        assert_eq!(
            python_tool(pipx_xdg.python.as_deref().unwrap()),
            PythonTool::Pipx
        );
        let uv = with("/home/s/.local/share/uv/tools/hoocode/bin/python");
        assert_eq!(
            package_manager_commands(InstallMethod::Pip, &uv),
            vec![words(&["uv", "tool", "upgrade", "hoocode"])]
        );
        assert_eq!(
            update_command_in(InstallMethod::Pip, &uv),
            Some(UV_TOOL_UPDATE_COMMAND)
        );
        // Any other Python: pip through that interpreter, so the update lands
        // in the environment hoocode runs from.
        let venv = with("/work/.venv/bin/python");
        assert_eq!(
            package_manager_commands(InstallMethod::Pip, &venv),
            vec![words(&[
                "/work/.venv/bin/python",
                "-m",
                "pip",
                "install",
                "-U",
                "hoocode"
            ])]
        );
        assert_eq!(
            update_command_in(InstallMethod::Pip, &venv),
            Some(PIP_UPDATE_COMMAND)
        );
    }

    #[test]
    fn package_manager_failures_get_a_hint() {
        assert!(
            package_manager_hint("error: externally-managed-environment\n")
                .unwrap()
                .contains("pipx install hoocode")
        );
        assert!(package_manager_hint("npm ERR! code EACCES")
            .unwrap()
            .contains("not writable"));
        assert_eq!(package_manager_hint("npm ERR! 404"), None);
    }

    #[test]
    fn sha256_matches_install_sh_rules() {
        // The well-known SHA-256 of the empty string.
        let empty_hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let sums = format!("{empty_hash}  hoocode-x.tar.gz\n");
        assert_eq!(verify_sha256(b"", &sums, "hoocode-x.tar.gz"), Ok(()));
        // BSD-style `*` markers match too.
        let sums = format!("{empty_hash} *hoocode-x.tar.gz\n");
        assert_eq!(verify_sha256(b"", &sums, "hoocode-x.tar.gz"), Ok(()));
        let err = verify_sha256(b"x", &sums, "hoocode-x.tar.gz").unwrap_err();
        assert!(err.contains("checksum mismatch"), "{err}");
        let err = verify_sha256(b"", "abc def\n", "hoocode-x.tar.gz").unwrap_err();
        assert!(
            err.contains("not listed in the release SHA256SUMS"),
            "{err}"
        );
    }

    /// A gzipped tar holding `files` (`name` in, bytes out).
    fn test_archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar_data = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_data);
            for (name, contents) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(contents.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append_data(&mut header, name, *contents).unwrap();
            }
            builder.finish().unwrap();
        }
        let mut gz = Vec::new();
        {
            let mut encoder = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
            encoder.write_all(&tar_data).unwrap();
            encoder.finish().unwrap();
        }
        gz
    }

    #[test]
    fn extraction_reads_only_the_release_binary() {
        let target = "x86_64-unknown-linux-musl";
        let archive = test_archive(&[
            ("hoocode-x86_64-unknown-linux-musl/README.md", b"docs"),
            (&format!("hoocode-{target}/hoocode"), b"new-binary-bytes"),
        ]);
        assert_eq!(
            extract_binary_from_archive(&archive, target).unwrap(),
            b"new-binary-bytes"
        );
        let archive = test_archive(&[("other/hoocode", b"x")]);
        let err = extract_binary_from_archive(&archive, target).unwrap_err();
        assert!(err.contains("did not contain"), "{err}");
        let err = extract_binary_from_archive(b"not a gzip", target).unwrap_err();
        assert!(err.contains("bad archive"), "{err}");
    }

    #[test]
    #[cfg(unix)]
    fn replace_binary_at_swaps_an_executable() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("hoocode");
        std::fs::write(&exe, b"old").unwrap();
        let script = b"#!/bin/sh\necho hoocode 9.9.9\n";
        let out = replace_binary_at(&exe, script, Some("9.9.9")).unwrap();
        // The real path: macOS temp dirs sit under the `/private` link.
        assert_eq!(out, std::fs::canonicalize(&exe).unwrap());
        assert_eq!(std::fs::read(&exe).unwrap(), script);
        assert_no_temp_left(dir.path());
        // A replacement that cannot start is refused and the old file stays.
        let before = std::fs::read(&exe).unwrap();
        let err = replace_binary_at(&exe, b"not an executable", None).unwrap_err();
        assert!(err.contains("does not run"), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), before);
        assert_no_temp_left(dir.path());
    }

    /// No `.hoocode.new.*` or `.hoo.new.*` file is left in `dir`.
    fn assert_no_temp_left(dir: &Path) {
        let left: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(".hoocode.new") || name.starts_with(".hoo.new"))
            .collect();
        assert!(left.is_empty(), "temp files left: {left:?}");
    }

    #[test]
    #[cfg(unix)]
    fn an_update_started_through_the_hoo_link_replaces_the_real_binary() {
        // macOS reports the path a binary was started by: run as `hoo`, the
        // running exe is `~/.hoocode/bin/hoo`, the link. The update must land
        // in `hoocode` and leave `hoo` a link to it.
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("hoocode");
        std::fs::write(&exe, b"old").unwrap();
        let alias = dir.path().join("hoo");
        std::os::unix::fs::symlink("hoocode", &alias).unwrap();
        let script = b"#!/bin/sh\necho 9.9.9\n";
        let out = replace_binary_at(&alias, script, Some("9.9.9")).unwrap();
        assert_eq!(out, std::fs::canonicalize(&exe).unwrap());
        assert_eq!(std::fs::read(&exe).unwrap(), script);
        assert!(std::fs::symlink_metadata(&alias)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read(&alias).unwrap(),
            script,
            "hoo runs the new binary"
        );
        assert_no_temp_left(dir.path());
    }

    #[test]
    #[cfg(unix)]
    fn a_binary_reporting_another_version_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("hoocode");
        std::fs::write(&exe, b"old").unwrap();
        let err = replace_binary_at(&exe, b"#!/bin/sh\necho 1.0.7\n", Some("1.0.8")).unwrap_err();
        assert!(err.contains("not 1.0.8"), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_no_temp_left(dir.path());
        // A `v` prefix and stderr output both count, as `--version` prints
        // to stderr when piped.
        replace_binary_at(&exe, b"#!/bin/sh\necho v1.0.8 >&2\n", Some("1.0.8")).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn after_a_package_update_the_restart_runs_the_first_hoocode_on_path_if_it_is_new() {
        use std::os::unix::fs::PermissionsExt;
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let write = |dir: &Path, body: &str| {
            let exe = dir.join("hoocode");
            std::fs::write(&exe, body).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            exe
        };
        let new = write(second.path(), "#!/bin/sh\necho 1.0.9\n");
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        // Nothing in the first dir: the second one's launcher runs the new release.
        assert_eq!(launcher_reporting_in(&path, "1.0.9"), Some(new));
        // A file that is not executable is skipped, as a shell would.
        std::fs::write(first.path().join("hoocode"), "#!/bin/sh\necho 1.0.9\n").unwrap();
        assert_eq!(
            launcher_reporting_in(&path, "1.0.9"),
            Some(second.path().join("hoocode"))
        );
        // An older install first on PATH is what a shell would start: no restart.
        write(first.path(), "#!/bin/sh\necho 1.0.8\n");
        assert_eq!(launcher_reporting_in(&path, "1.0.9"), None);
        // One that does not start: no restart.
        write(first.path(), "#!/bin/sh\nexit 3\n");
        assert_eq!(launcher_reporting_in(&path, "1.0.9"), None);
    }

    #[test]
    fn a_restart_opens_the_saved_session_with_the_kept_flags() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let restart = Restart {
            program: PathBuf::from("/opt/hoocode"),
            session_file: Some(file.clone()),
            version: "1.0.9".into(),
        };
        let flags = vec!["--model".to_string(), "sonnet".to_string()];
        // Not written yet: it held nothing, and the new program starts fresh.
        assert_eq!(restart_args(&restart, &flags), ["--model", "sonnet"]);
        assert!(
            !restart_failed_message(&restart, &std::io::Error::other("x")).contains("--session")
        );
        std::fs::write(&file, "{}\n").unwrap();
        let args = restart_args(&restart, &flags);
        assert_eq!(args[..3], ["--model", "sonnet", "--session"]);
        assert_eq!(PathBuf::from(&args[3]), file);
        let message = restart_failed_message(&restart, &std::io::Error::other("no such file"));
        assert!(
            message.starts_with("hoocode 1.0.9 is installed, but it did not start: no such file")
        );
        assert!(message.contains(&format!("hoocode --session {}", file.display())));
        let unsaved = Restart {
            session_file: None,
            ..restart
        };
        assert_eq!(
            restart_args(&unsaved, &[]),
            Vec::<std::ffi::OsString>::new()
        );
    }

    #[test]
    fn a_restart_asked_for_is_taken_once() {
        let restart = Restart {
            program: PathBuf::from("/opt/hoocode"),
            session_file: None,
            version: "1.0.9".into(),
        };
        request_restart(restart.clone());
        assert_eq!(take_restart(), Some(restart));
        assert_eq!(take_restart(), None);
    }

    #[test]
    #[cfg(unix)]
    fn an_exec_that_cannot_start_returns_its_error() {
        let dir = tempfile::tempdir().unwrap();
        let restart = Restart {
            program: dir.path().join("missing"),
            session_file: None,
            version: "1.0.9".into(),
        };
        let error = exec_restart(&restart, &[]);
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    #[cfg(unix)]
    fn a_hoo_copy_left_by_an_old_update_is_linked_again() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("hoocode");
        std::fs::write(&exe, b"new").unwrap();
        let alias = dir.path().join("hoo");
        std::fs::write(&alias, b"old copy").unwrap();
        assert!(relink_alias(&exe));
        assert!(std::fs::symlink_metadata(&alias)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&alias).unwrap(), b"new");
        // Already a link, or not beside `hoocode`: left alone.
        assert!(!relink_alias(&exe));
        assert!(!relink_alias(&dir.path().join("other")));
        assert_no_temp_left(dir.path());
    }

    #[test]
    fn moving_the_old_binary_aside_swaps_and_rolls_back() {
        // The Windows path, run everywhere: a running exe there can be
        // renamed but not overwritten.
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("hoocode.exe");
        let tmp = dir.path().join(".hoocode.new.1.exe");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&tmp, b"new").unwrap();
        swap_into_place(&tmp, &exe, true).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(
            std::fs::read(dir.path().join("hoocode.exe.old")).unwrap(),
            b"old"
        );
        assert!(!tmp.exists());
        // The next swap drops the previous `.old` first.
        std::fs::write(&tmp, b"newer").unwrap();
        swap_into_place(&tmp, &exe, true).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"newer");
        assert_eq!(
            std::fs::read(dir.path().join("hoocode.exe.old")).unwrap(),
            b"new"
        );
        // A missing new file fails and puts the old binary back.
        let err = swap_into_place(&dir.path().join("missing"), &exe, true);
        assert!(err.is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"newer");
    }

    #[test]
    #[cfg(unix)]
    fn a_child_gets_no_stdin_and_is_stopped_at_its_timeout() {
        // stdin is closed: `cat` ends at once instead of reading the TUI's keys.
        let out = run_captured(&"cat".into(), &[], Duration::from_secs(10)).unwrap();
        assert!(out.success);
        let started = std::time::Instant::now();
        let err = run_captured(&"sleep".into(), &["5".into()], Duration::from_millis(300))
            .err()
            .unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
        let missing = run_captured(
            &"no-such-program-hoocode".into(),
            &[],
            Duration::from_secs(1),
        )
        .err()
        .unwrap();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn strip_deleted_suffix_drops_the_linux_replaced_binary_marker() {
        // Linux reports `/proc/self/exe` as `<path> (deleted)` when the
        // binary was replaced under a running process (install.sh re-run or
        // a previous `hoocode update`). The updater must use the real path.
        assert_eq!(
            strip_deleted_suffix(Path::new("/home/u/.hoocode/bin/hoocode (deleted)")),
            PathBuf::from("/home/u/.hoocode/bin/hoocode")
        );
        assert_eq!(
            strip_deleted_suffix(Path::new("/home/u/.hoocode/bin/hoocode")),
            PathBuf::from("/home/u/.hoocode/bin/hoocode")
        );
        // Only a trailing marker is stripped.
        assert_eq!(
            strip_deleted_suffix(Path::new("/tmp/my (deleted) tool/hoocode")),
            PathBuf::from("/tmp/my (deleted) tool/hoocode")
        );
    }

    #[test]
    #[cfg(unix)]
    fn replace_binary_at_handles_a_deleted_suffix_path() {
        // Regression test for Omarchy ARM self-update: the running hoocode
        // reported its exe as `hoocode (deleted)` and the update created a
        // sibling file with that literal name instead of replacing hoocode.
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("hoocode");
        std::fs::write(&exe, b"old").unwrap();
        let deleted = PathBuf::from(format!("{} (deleted)", exe.display()));
        let script = b"#!/bin/sh\necho hoocode 9.9.9\n";
        let out = replace_binary_at(&deleted, script, Some("9.9.9")).unwrap();
        assert_eq!(out, std::fs::canonicalize(&exe).unwrap());
        assert_eq!(std::fs::read(&exe).unwrap(), script);
        assert!(
            !deleted.exists(),
            "must not create a `hoocode (deleted)` file"
        );
        assert_no_temp_left(dir.path());
    }

    #[test]
    fn package_manager_output_keeps_the_tail() {
        let stdout = (1..=20)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes();
        let tail = command_output_tail(&stdout, b"warn: something\n");
        assert!(tail.contains("line 20"), "{tail}");
        assert!(tail.contains("warn: something"), "{tail}");
        assert!(!tail.contains("line 1\n"), "{tail}");
        assert_eq!(command_output_tail(b"", b""), "");
    }

    #[test]
    fn update_help_prints_usage_on_stdout_and_exits_0() {
        for flag in ["--help", "-h"] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run_update_command(&[flag.to_string()], &mut out, &mut err);
            assert_eq!(code, 0, "{flag}");
            let text = String::from_utf8(out).unwrap();
            assert!(text.starts_with("Usage: hoocode update"), "{text}");
            assert!(
                !text.contains("To update hoocode"),
                "help does not run the check"
            );
            assert!(err.is_empty(), "{flag}");
        }
    }

    #[test]
    fn update_unknown_argument_is_an_error_with_usage_on_stderr_exit_2() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_update_command(&["--bogus".to_string()], &mut out, &mut err);
        assert_eq!(code, 2);
        assert!(out.is_empty());
        let text = String::from_utf8(err).unwrap();
        assert!(
            text.starts_with("Error: Unknown option: --bogus\n\nUsage: hoocode update"),
            "{text}"
        );
    }

    #[test]
    fn notice_only_for_a_newer_release() {
        let cmd = Some(CURL_UPDATE_COMMAND);
        assert_eq!(
            available_update(Some("0.1.18"), "0.1.17", cmd),
            Some(UpdateAvailable {
                running: "0.1.17".into(),
                latest: "0.1.18".into(),
                command: cmd,
            })
        );
        assert_eq!(available_update(Some("0.1.17"), "0.1.17", cmd), None);
        assert_eq!(available_update(None, "0.1.17", cmd), None);
    }

    #[test]
    fn notice_text_names_versions_and_command() {
        let update = UpdateAvailable {
            running: "0.1.17".into(),
            latest: "0.1.18".into(),
            command: Some(NPM_UPDATE_COMMAND),
        };
        let (title, body) = notice_text(&update);
        assert_eq!(title, "hoocode 0.1.18 is available (you have 0.1.17)");
        assert_eq!(body, vec![format!("Update: {NPM_UPDATE_COMMAND}")]);
        let (_, body) = notice_text(&UpdateAvailable {
            command: None,
            ..update
        });
        assert_eq!(body.len(), 1);
        assert!(body[0].contains("tool you installed it with"));
    }

    #[test]
    fn state_file_is_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(STATE_FILE);
        assert_eq!(read_state(&path), CheckState::default());
        let state = CheckState {
            checked_at: Some(7),
            latest: None,
        };
        write_state(&path, &state);
        assert_eq!(read_state(&path), state);
    }
}
