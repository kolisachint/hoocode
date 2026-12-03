#!/usr/bin/env bash
# Ensure the pinned Rust toolchain (rust-toolchain.toml) works in this repo.
# Used by the SessionStart hook (.claude/settings.json): one command runs it
# first, then the nextest install, the prune and the warm-up, in that order
# (hooks in one group run in parallel, so they are chained in one command).
#
# - Does nothing when `cargo -V` already works in the repo dir.
# - Otherwise reinstalls the channel: uninstall, then install with the minimal
#   profile plus rustfmt and clippy.
# - Always exits 0 and prints one `ensure_toolchain:` line. Failures are
#   reported in that line, never fatal to the session.
#
# Usage: scripts/dev/ensure_toolchain.sh
set -u

repo="${CLAUDE_PROJECT_DIR:-$(cd "$(dirname "$0")/../.." && pwd)}"
cd "$repo" 2>/dev/null || { echo "ensure_toolchain: cannot enter $repo; skipped"; exit 0; }

toml="rust-toolchain.toml"
if [ ! -f "$toml" ]; then
  echo "ensure_toolchain: no $toml; skipped"
  exit 0
fi

channel="$(sed -n 's/^channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$toml" | head -n 1)"
if [ -z "$channel" ]; then
  echo "ensure_toolchain: no channel in $toml; skipped"
  exit 0
fi

if ! command -v rustup >/dev/null 2>&1; then
  echo "ensure_toolchain: rustup not found; cannot check $channel"
  exit 0
fi

if ver="$(cargo -V 2>/dev/null)"; then
  echo "ensure_toolchain: ok, $ver"
  exit 0
fi

if ! timeout 120 rustup toolchain uninstall "$channel" >/dev/null 2>&1; then
  echo "ensure_toolchain: uninstall of $channel failed; trying install anyway"
fi

if timeout 300 rustup toolchain install "$channel" --profile minimal -c rustfmt -c clippy >/dev/null 2>&1 \
  && ver="$(cargo -V 2>/dev/null)"; then
  echo "ensure_toolchain: reinstalled $channel, now $ver"
else
  echo "ensure_toolchain: could not reinstall $channel; cargo still not working"
fi
exit 0
