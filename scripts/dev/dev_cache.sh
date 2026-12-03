#!/usr/bin/env bash
# Prebuilt dev dependency cache (EN-16, EN-31, docs/design/README.md Engineering).
#
# The cache packs every compiled unit under target/debug, hoocode units and test
# binaries included: build/ (cargo 1.100's build-dir layout,
# build/<package>/<hash>/{fingerprint,out}), and deps/ and .fingerprint/ where an
# older cargo made them; plus dev-cache.commit (the commit it
# was built from). It is a GitHub prerelease asset (`dev-cache`), unpacked at
# cloud session start. Keyed by rustc version and Cargo.lock.
#
# Fetch (EN-31): after a fresh unpack, the mtimes of the checkout are set so that
# only crates whose files changed since dev-cache.commit are rebuilt. Unchanged
# tracked files get a fixed old mtime; changed files (diff to that commit, plus
# uncommitted and untracked) get the current time. Cargo marks path crates stale
# by mtime.
#
# Subcommands:
#   key                      print dev-cache-<rustc version>-<Cargo.lock sha256, 16 hex>
#   pack <outdir>            write <outdir>/<key>.tar.gz and, when zstd is installed,
#                            <key>.tar.zst, each with a .sha256, from the target dir.
#                            The gzip copy serves sessions without zstd
#   unpack <file> <target>   verify the sha256 next to <file>, then extract into <target>
#   fetch                    session start: download and unpack the matching asset,
#                            then set mtimes (EN-31). Always exits 0.
#   mtimes                   run the fetch mtime step on the target dir (testing)
#
# Env: CARGO_TARGET_DIR (default <repo>/target), HOOCODE_DEVCACHE=0 disables fetch.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
RELEASE_URL="https://github.com/kolisachint/hoocode/releases/download/dev-cache"

die() {
  echo "dev_cache: $*" >&2
  exit 1
}

# Target dir, absolute. Relative CARGO_TARGET_DIR is taken from the repo root.
target_dir() {
  local t="${CARGO_TARGET_DIR:-target}"
  case $t in /*) ;; *) t="$REPO/$t" ;; esac
  printf '%s\n' "$t"
}

key() {
  local rustc_ver lock_hash
  rustc_ver="$(cd "$REPO" && rustc -V | awk '{print $2}')"
  # Hash only third-party entries (those with a `source`): a release bumps
  # the workspace versions in Cargo.lock, which must not change the key.
  lock_hash="$(awk '
    /^\[\[package\]\]/ { if (blk != "" && ext) printf "%s", blk; blk = ""; ext = 0 }
    { blk = blk $0 "\n" }
    /^source = / { ext = 1 }
    END { if (blk != "" && ext) printf "%s", blk }
  ' "$REPO/Cargo.lock" | sha256sum | cut -c1-16)"
  printf 'dev-cache-%s-%s\n' "$rustc_ver" "$lock_hash"
}

# True when the target already holds compiled units (either cargo layout).
has_units() {
  local d
  for d in build deps .fingerprint; do
    [[ -n "$(ls -A "$1/debug/$d" 2>/dev/null)" ]] && return 0
  done
  return 1
}

cmd_pack() {
  local outdir="${1:?usage: dev_cache.sh pack <outdir>}"
  local tgt k sha tarball gz out="" max_bytes=$((1800 * 1024 * 1024)) size_bytes f
  local -a written
  tgt="$(target_dir)"
  local -a members=()
  local d
  for d in debug/build debug/deps debug/.fingerprint; do
    [[ -d "$tgt/$d" ]] && members+=("$d")
  done
  has_units "$tgt" || die "no compiled units under $tgt/debug to pack"
  k="$(key)"
  sha="$(git -C "$REPO" rev-parse HEAD)" || die "cannot read HEAD in $REPO"
  printf '%s\n' "$sha" >"$tgt/dev-cache.commit"
  mkdir -p "$outdir"
  tarball="$outdir/$k.tar"
  tar -C "$tgt" -cf "$tarball" "${members[@]}" .rustc_info.json dev-cache.commit
  # The stamp marks a fetched target (prune_target.sh reads it): not this one.
  rm -f "$tgt/dev-cache.commit"
  gz="gzip"
  command -v pigz >/dev/null 2>&1 && gz="pigz"
  "$gz" -6 -c "$tarball" >"$outdir/$k.tar.gz.partial"
  mv -f "$outdir/$k.tar.gz.partial" "$outdir/$k.tar.gz"
  written=("$outdir/$k.tar.gz")
  if command -v zstd >/dev/null 2>&1; then
    out="$outdir/$k.tar.zst"
    zstd -q -T0 -10 -f -o "$out.partial" "$tarball"
    mv -f "$out.partial" "$out"
    written+=("$out")
  else
    echo "dev_cache: zstd not installed, writing gzip only" >&2
  fi
  rm -f "$tarball"
  # GitHub's asset limit is 2 GiB; fail well below it.
  for f in "${written[@]}"; do
    size_bytes="$(stat -c %s "$f")"
    ((size_bytes <= max_bytes)) || die "$f is $size_bytes bytes, over the 1.8 GiB budget: split into two assets (third-party, hoocode) or drop the clippy units"
  done
  (cd "$outdir" && sha256sum "$k.tar.gz" >"$k.tar.gz.sha256")
  if [[ -n "$out" ]]; then
    (cd "$outdir" && sha256sum "$k.tar.zst" >"$k.tar.zst.sha256")
  fi
  local sizes="$(du -h "$outdir/$k.tar.gz" | cut -f1) gzip"
  if [[ -n "$out" ]]; then
    sizes+=", $(du -h "$out" | cut -f1) zstd"
  fi
  echo "dev_cache: packed $k at commit ${sha:0:7} ($sizes) in $outdir"
}

# Verifies and extracts; returns non-zero on failure (no exit), so fetch can use it.
unpack_file() {
  local file="$1" dest="$2" dir base
  dir="$(cd "$(dirname "$file")" && pwd)" || return 1
  base="$(basename "$file")"
  [[ -f "$dir/$base.sha256" ]] || { echo "dev_cache: missing $dir/$base.sha256" >&2; return 1; }
  (cd "$dir" && sha256sum -c --status "$base.sha256") || { echo "dev_cache: sha256 mismatch for $file" >&2; return 1; }
  mkdir -p "$dest" || return 1
  case "$base" in
    *.tar.zst) zstd -q -d -c "$file" | tar -C "$dest" -xf - ;;
    *.tar.gz) tar -C "$dest" -xzf "$file" ;;
    *) echo "dev_cache: unknown archive type: $file" >&2; return 1 ;;
  esac
}

cmd_unpack() {
  local file="${1:?usage: dev_cache.sh unpack <file> <targetdir>}"
  local dest="${2:?usage: dev_cache.sh unpack <file> <targetdir>}"
  unpack_file "$file" "$dest" || die "unpack failed: $file"
}

# Downloads into $2 (a temp dir) and unpacks into $3. Returns non-zero on any
# failure; the caller removes the temp dir and prints the miss line.
fetch_asset() {
  local name="$1" tmp="$2" tgt="$3"
  curl -fsSL --retry 2 --max-time 600 -o "$tmp/$name.sha256" "$RELEASE_URL/$name.sha256" || return 1
  curl -fsSL --retry 2 --max-time 600 -o "$tmp/$name" "$RELEASE_URL/$name" || return 1
  unpack_file "$tmp/$name" "$tgt" || {
    # Remove what a failed extraction left; the dirs were empty or absent.
    rm -rf "$tgt/debug/deps" "$tgt/debug/build" "$tgt/debug/.fingerprint" "$tgt/dev-cache.commit"
    return 1
  }
}

# EN-31 mtime plan. Args: repo, sha. Prints the number of changed paths and sets
# mtimes: tracked files not changed since sha get 2000-01-01 UTC, changed paths
# that exist get the current time. Changed = diff sha..HEAD, plus every path in
# the working tree status (staged, unstaged, untracked; both names of a rename).
mtime_plan() {
  python3 -I - "$1" "$2" <<'PY'
import os
import subprocess
import sys

repo, sha = sys.argv[1], sys.argv[2]


def git(*args):
    return subprocess.run(["git", "-C", repo, *args], check=True, capture_output=True).stdout


changed = set()
for p in git("diff", "--no-renames", "--name-only", "-z", sha, "HEAD").split(b"\0"):
    if p:
        changed.add(p)
# Porcelain v1 -z: "XY path"; a rename (R in X or Y) is followed by the original path.
entries = git("status", "--porcelain", "-z", "--untracked-files=all").split(b"\0")
i = 0
while i < len(entries):
    e = entries[i]
    i += 1
    if len(e) < 4:
        continue
    changed.add(e[3:])
    if b"R" in e[:2]:
        if i < len(entries) and entries[i]:
            changed.add(entries[i])
        i += 1

root = os.fsencode(repo)
OLD = 946684800  # 2000-01-01 00:00:00 UTC
for p in git("ls-files", "-z").split(b"\0"):
    if not p or p in changed:
        continue
    path = os.path.join(root, p)
    if os.path.lexists(path):
        os.utime(path, (OLD, OLD), follow_symlinks=False)
for p in changed:
    path = os.path.join(root, p)
    if os.path.lexists(path):
        os.utime(path, None, follow_symlinks=False)
print(len(changed))
PY
}

# EN-31: called by fetch after a fresh unpack, and by `mtimes`. Args: target dir,
# key, optional suffix for the line. Prints exactly one line and returns 0. Touches nothing when the cache
# commit is missing or cannot be fetched. Finally touches dev-cache.commit so its
# mtime records the fetch time (prune_target.sh reads it).
set_mtimes() {
  local tgt="$1" key="$2" extra="${3:-}" sha="" avail=0 n="" s7="unknown"
  if [[ -s "$tgt/dev-cache.commit" ]]; then
    sha="$(tr -d '[:space:]' <"$tgt/dev-cache.commit")"
  fi
  [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || sha=""
  if [[ -n "$sha" ]]; then
    s7="${sha:0:7}"
    if git -C "$REPO" cat-file -e "$sha^{commit}" 2>/dev/null ||
      git -C "$REPO" fetch -q --depth=1 origin "$sha" 2>/dev/null; then
      avail=1
    fi
  fi
  if ((avail)); then
    n="$(mtime_plan "$REPO" "$sha" 2>/dev/null)" || n=""
  fi
  if [[ -n "$n" ]]; then
    echo "dev_cache: hit $key, $n files changed since $s7$extra"
  else
    echo "dev_cache: hit $key, cache commit $s7 not available, every file treated as changed$extra"
  fi
  touch -c "$tgt/dev-cache.commit" 2>/dev/null || true
}

cmd_fetch() {
  [[ "${HOOCODE_DEVCACHE:-1}" == "0" ]] && return 0
  local tgt k tmp start secs size name
  tgt="$(target_dir)"
  if has_units "$tgt"; then
    return 0
  fi
  if ! k="$(key 2>/dev/null)"; then
    echo "dev_cache: miss (no rustc), building from source"
    return 0
  fi
  # zstd is smaller and faster to unpack; gzip is always there.
  name="$k.tar.gz"
  command -v zstd >/dev/null 2>&1 && name="$k.tar.zst"
  if ! tmp="$(mktemp -d 2>/dev/null)"; then
    echo "dev_cache: miss $k (no temp dir), building from source"
    return 0
  fi
  start="$(date +%s)"
  if fetch_asset "$name" "$tmp" "$tgt" 2>/dev/null; then
    secs=$(($(date +%s) - start))
    size="$(du -h "$tmp/$name" | cut -f1)"
    set_mtimes "$tgt" "$k" " ($name, $size, ${secs}s)" || true
  else
    echo "dev_cache: miss $k, building from source"
  fi
  rm -rf "$tmp"
  return 0
}

case "${1:-}" in
  key) key ;;
  pack) shift; cmd_pack "$@" ;;
  unpack) shift; cmd_unpack "$@" ;;
  fetch) cmd_fetch || true ;;
  mtimes) set_mtimes "$(target_dir)" "$(key 2>/dev/null || echo unknown)" ;;
  *) die "usage: dev_cache.sh {key|pack <outdir>|unpack <file> <targetdir>|fetch|mtimes}" ;;
esac
