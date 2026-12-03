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
#   fetch                    session start: downloads and extracts in one stream, then
#                            checks the sha256, then sets mtimes (EN-31). Always exits 0.
#   mtimes                   run the fetch mtime step on the target dir (testing)
#
# Env: CARGO_TARGET_DIR (default <repo>/target), HOOCODE_DEVCACHE=0 disables fetch,
# HOOCODE_DEVCACHE_URL overrides the release download URL (testing).
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
RELEASE_URL="${HOOCODE_DEVCACHE_URL:-https://github.com/kolisachint/hoocode/releases/download/dev-cache}"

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
  # dev-cache.commit must name the sources the units were built from.
  [[ -z "$(git -C "$REPO" status --porcelain --untracked-files=no)" ]] ||
    die "tracked files differ from HEAD; pack only a clean checkout"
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

# Waits up to 60 s for file $1 to match the regex $2. The hash and byte-count
# writers run as process substitutions, which the shell does not wait for.
wait_for_file() {
  local f="$1" re="$2" i
  for ((i = 0; i < 600; i++)); do
    [[ -f "$f" && "$(cat "$f")" =~ $re ]] && return 0
    sleep 0.1
  done
  return 1
}

# Downloads $name from $RELEASE_URL and extracts it into $3 in one stream: curl
# -> tee -> (sha256 and byte count on side branches) -> decompress -> tar. $2 is
# a temp dir; on success it holds "bytes" (the archive size). Checks the sha256
# against $name.sha256 at the end. Returns non-zero on any failure, after
# removing what the extraction left; the caller removes the temp dir and prints
# the miss line. Runs inside `if` in cmd_fetch, so errexit is off here.
fetch_asset() {
  local name="$1" tmp="$2" tgt="$3" expected s ok=1
  local -a st
  curl -fsSL --retry 2 --max-time 600 -o "$tmp/$name.sha256" "$RELEASE_URL/$name.sha256" || return 1
  expected="$(awk 'NR == 1 { print $1; exit }' "$tmp/$name.sha256")"
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || return 1
  case "$name" in
    *.tar.zst | *.tar.gz) ;;
    *) echo "dev_cache: unknown archive type: $name" >&2; return 1 ;;
  esac
  mkdir -p "$tgt" || return 1
  rm -f "$tmp/got" "$tmp/bytes"
  if [[ "$name" == *.tar.zst ]]; then
    curl -fsSL --retry 2 --max-time 600 "$RELEASE_URL/$name" |
      tee >(sha256sum | cut -d' ' -f1 >"$tmp/got") >(wc -c >"$tmp/bytes") |
      zstd -q -d -c | tar -C "$tgt" -xf -
    st=("${PIPESTATUS[@]}")
  else
    curl -fsSL --retry 2 --max-time 600 "$RELEASE_URL/$name" |
      tee >(sha256sum | cut -d' ' -f1 >"$tmp/got") >(wc -c >"$tmp/bytes") |
      tar -C "$tgt" -xzf -
    st=("${PIPESTATUS[@]}")
  fi
  for s in "${st[@]}"; do ((s == 0)) || ok=0; done
  if ((ok)) && wait_for_file "$tmp/got" '^[0-9a-f]{64}$' && wait_for_file "$tmp/bytes" '^[0-9]+$' &&
    [[ "$(cat "$tmp/got")" == "$expected" ]]; then
    return 0
  fi
  echo "dev_cache: stream failed or sha256 mismatch for $name (status ${st[*]:-none})" >&2
  # Remove what a failed extraction left; the dirs were empty or absent, and
  # cargo's locks are held, so no build wrote there meanwhile.
  rm -rf "$tgt/debug/deps" "$tgt/debug/build" "$tgt/debug/.fingerprint" "$tgt/dev-cache.commit"
  return 1
}

# EN-31 mtime step. Args: repo, sha ("" when the cache commit is not
# available), pack time (mtime of the archive's dev-cache.commit, epoch s).
# Changed = diff sha..HEAD plus every path in the working tree status (staged,
# unstaged, untracked; both names of a rename or copy). Changed paths get NEW =
# max(now, pack time + 2), so they are newer than every unpacked unit even with
# clock skew; then the other tracked files get 2000-01-01 UTC. Changed paths are
# touched first, and the status is read again afterwards to catch files edited
# while the step ran. With no sha, or on any error, every tracked and untracked
# file gets NEW (every crate rebuilds: never a stale unit). Prints "<n>" or
# "all <n>".
mtime_plan() {
  python3 -I - "$1" "$2" "$3" <<'PY'
import errno
import os
import subprocess
import sys
import time

repo, sha, packed = sys.argv[1], sys.argv[2], float(sys.argv[3] or 0)
root = os.fsencode(repo)
OLD = 946684800  # 2000-01-01 00:00:00 UTC
NEW = max(time.time(), packed + 2)


def git(*args):
    # --no-optional-locks: no index refresh write, so a concurrent `git add`
    # or `git commit` in the session never meets our index.lock.
    return subprocess.run(["git", "--no-optional-locks", "-C", repo, *args],
                          check=True, capture_output=True).stdout


def split(out):
    return [p for p in out.split(b"\0") if p]


def status_paths():
    paths = set()
    # Porcelain v1 -z: "XY path"; a rename or copy is followed by its source path.
    entries = git("status", "--porcelain", "-z", "--untracked-files=all").split(b"\0")
    i = 0
    while i < len(entries):
        e = entries[i]
        i += 1
        if len(e) < 4:
            continue
        paths.add(e[3:])
        if b"R" in e[:2] or b"C" in e[:2]:
            if i < len(entries) and entries[i]:
                paths.add(entries[i])
            i += 1
    return paths


def changed_set():
    return set(split(git("diff", "--no-renames", "--name-only", "-z", sha, "HEAD"))) | status_paths()


def stamp(p, t):
    try:
        os.utime(os.path.join(root, p), (t, t), follow_symlinks=False)
    except OSError as ex:
        if ex.errno != errno.ENOENT:  # deleted meanwhile: cargo sees it missing
            raise


def all_new():
    paths = set(split(git("ls-files", "-z"))) | status_paths()
    for p in paths:
        stamp(p, NEW)
    print("all", len(paths))


if not sha:
    all_new()
    sys.exit(0)
try:
    changed = changed_set()
    for p in changed:
        stamp(p, NEW)
    for p in split(git("ls-files", "-z")):
        if p not in changed:
            stamp(p, OLD)
    # Edited while we ran: read the state again and stamp what is new.
    for _ in range(3):
        extra = changed_set() - changed
        if not extra:
            break
        for p in extra:
            stamp(p, NEW)
        changed |= extra
    else:
        raise RuntimeError("working tree still changing")
    print(len(changed))
except Exception:
    all_new()
PY
}

# EN-31: called by fetch after a fresh unpack (under cargo's locks), and by
# `mtimes`. Args: target dir, key, optional suffix for the line. Prints exactly
# one line and returns 0. Finally touches dev-cache.commit so its mtime records
# the fetch time (prune_target.sh reads it).
set_mtimes() {
  local tgt="$1" key="$2" extra="${3:-}" sha="" avail=0 n="" s7="unknown" packed=0
  if [[ -s "$tgt/dev-cache.commit" ]]; then
    sha="$(tr -d '[:space:]' <"$tgt/dev-cache.commit")"
    packed="$(stat -c %Y "$tgt/dev-cache.commit" 2>/dev/null || echo 0)"
  fi
  [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || sha=""
  if [[ -n "$sha" ]]; then
    s7="${sha:0:7}"
    if git -C "$REPO" cat-file -e "$sha^{commit}" 2>/dev/null; then
      avail=1
    elif [[ "$(git -C "$REPO" rev-parse --is-shallow-repository 2>/dev/null)" == "true" ]]; then
      # --depth only in a shallow clone: in a full clone it would make it shallow.
      git -C "$REPO" fetch -q --depth=1 origin "$sha" 2>/dev/null && avail=1
    else
      git -C "$REPO" fetch -q origin "$sha" 2>/dev/null && avail=1
    fi
  fi
  ((avail)) || sha=""
  n="$(mtime_plan "$REPO" "$sha" "$packed" 2>/dev/null)" || n=""
  case "$n" in
    "" | all*)
      echo "dev_cache: hit $key, cache commit $s7 not available or the mtime step failed, every file treated as changed$extra"
      ;;
    *) echo "dev_cache: hit $key, $n files changed since $s7$extra" ;;
  esac
  touch -c "$tgt/dev-cache.commit" 2>/dev/null || true
}

cmd_fetch() {
  [[ "${HOOCODE_DEVCACHE:-1}" == "0" ]] && return 0
  local tgt k tmp start secs size name bytes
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
  # Hold cargo's build and artifact locks while the target is being filled, so
  # a cargo command started meanwhile waits ("Blocking waiting for file lock").
  mkdir -p "$tgt/debug" 2>/dev/null || true
  if command -v flock >/dev/null 2>&1; then
    exec 7>"$tgt/debug/.cargo-build-lock" 8>"$tgt/debug/.cargo-lock" &&
      flock -x 7 && flock -x 8 || true
  fi
  # A build that held the locks first may have filled the target: keep it.
  if has_units "$tgt"; then
    exec 7>&- 8>&- 2>/dev/null || true
    rm -rf "$tmp"
    return 0
  fi
  if fetch_asset "$name" "$tmp" "$tgt" 2>/dev/null; then
    secs=$(($(date +%s) - start))
    bytes="$(cat "$tmp/bytes")"
    if command -v numfmt >/dev/null 2>&1; then
      size="$(numfmt --to=iec "$bytes")"
    else
      size="$bytes bytes"
    fi
    set_mtimes "$tgt" "$k" " ($name, $size, ${secs}s)" || true
  else
    echo "dev_cache: miss $k, building from source"
  fi
  rm -rf "$tmp"
  exec 7>&- 8>&- 2>/dev/null || true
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
