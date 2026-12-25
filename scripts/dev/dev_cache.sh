#!/usr/bin/env bash
# Prebuilt dev dependency cache (EN-16, EN-31, docs/design/README.md Engineering).
#
# The cache packs every compiled unit under target/debug, hoocode units and test
# binaries included: build/ (cargo 1.100's build-dir layout,
# build/<package>/<hash>/{fingerprint,out}), and deps/ and .fingerprint/ where an
# older cargo made them; plus dev-cache.commit (the commit it
# was built from). It is a GitHub prerelease asset (`dev-cache`), unpacked at
# session start. Keyed by host, rustc version, CARGO_HOME and Cargo.lock.
#
# Hosts: x86_64-unknown-linux-gnu (cloud sessions), aarch64-apple-darwin
# (the user's Mac) and aarch64-unknown-linux-gnu (Linux ARM boxes).
# Cargo's fingerprints hold the absolute path of registry
# sources, so a cache only hits under the same CARGO_HOME it was built with
# (measured 2026-12-03: another CARGO_HOME rebuilt every unit; another repo
# path or RUSTUP_HOME rebuilt none). That is why CARGO_HOME is in the key.
# The script runs on bash 3.2 and BSD tools (macOS) as well as GNU.
#
# Fetch (EN-31): after a fresh unpack, the mtimes of the checkout are set so that
# only crates whose files changed since dev-cache.commit are rebuilt. Unchanged
# tracked files get a fixed old mtime; changed files (diff to that commit, plus
# uncommitted and untracked) get the current time. Cargo marks path crates stale
# by mtime.
#
# Subcommands:
#   key                      print dev-cache-<host>-<rustc version>-<CARGO_HOME sha256,
#                            8 hex>-<Cargo.lock sha256, 16 hex>
#   publish <outdir>         upload <outdir>/<key>.tar.* to the `dev-cache` prerelease
#                            (CI; needs gh and GH_TOKEN), keep this host's newest 3
#                            keys, and set this host's line in the release notes.
#                            Uploads go to tmp-* names first, with a time limit and
#                            retries, then replace the old assets (.sha256 last)
#   pack <outdir>            write <outdir>/<key>.tar.gz and, when zstd is installed,
#                            <key>.tar.zst, each with a .sha256, from the target dir.
#                            The gzip copy serves sessions without zstd
#   unpack <file> <target>   verify the sha256 next to <file>, then extract into <target>
#   fetch                    session start, only when the target holds no units:
#                            downloads and extracts in one stream (zstd if installed and
#                            published, else gzip), checks the sha256, then sets mtimes
#                            (EN-31). Always exits 0.
#   mtimes                   run the fetch mtime step on the target dir (testing)
#
# Env: CARGO_TARGET_DIR (default <repo>/target), HOOCODE_DEVCACHE=0 disables fetch,
# HOOCODE_DEVCACHE_URL overrides the release download URL (testing),
# HOOCODE_DEVCACHE_UPLOAD_TIMEOUT the seconds one publish upload may take (300).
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

# Cargo's own view of the build dir (where units live) and the artifact dir,
# so a target-dir or build-dir set in a cargo config is honoured. Prints two
# lines; falls back to target_dir() for both.
cargo_dirs() {
  local out
  if out="$(cd "$REPO" && cargo metadata --no-deps --format-version 1 --offline 2>/dev/null |
    python3 -I -c 'import json, sys
d = json.load(sys.stdin)
t = d["target_directory"]
print(d.get("build_directory") or t)
print(t)' 2>/dev/null)" && [[ -n "$out" ]]; then
    printf '%s\n' "$out"
  else
    target_dir
    target_dir
  fi
}

# True when the build dir holds units outside debug/ (release, another target
# triple, a tool's own profile). The mtime step would make those look fresh
# against sources changed since they were built, so fetch leaves such a dir alone.
other_units() {
  local d
  while IFS= read -r d; do
    case "$d" in "$1/debug/"*) continue ;; esac
    [[ -n "$(ls -A "$d" 2>/dev/null)" ]] && return 0
  done < <(find "$1" -mindepth 2 -maxdepth 3 -type d \( -name build -o -name deps -o -name .fingerprint \) 2>/dev/null)
  return 1
}

# Takes an exclusive flock on each fd given, waiting at most 30 s in all.
# macOS has no flock(1): python3 takes the same flock(2) lock on the inherited
# fd, and the lock stays held by this shell's open fd after python exits.
lock_fds() {
  if command -v flock >/dev/null 2>&1; then
    local fd
    for fd in "$@"; do flock -x -w 30 "$fd" || return 1; done
  else
    python3 -I -c 'import fcntl, sys, time
end = time.time() + 30
for fd in sys.argv[1:]:
    while True:
        try:
            fcntl.flock(int(fd), fcntl.LOCK_EX | fcntl.LOCK_NB)
            break
        except BlockingIOError:
            if time.time() > end:
                sys.exit(1)
            time.sleep(0.2)' "$@" 2>/dev/null
  fi
}

# Portable helpers: GNU coreutils on Linux, BSD tools on macOS.
sha256_stdin() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1
}
sha256_line() { # "<hash>  <name>" for file $1 in the current dir, like sha256sum
  printf '%s  %s\n' "$(sha256_stdin <"$1")" "$1"
}
file_size() { wc -c <"$1" | tr -d ' '; }
file_mtime() { stat -c %Y "$1" 2>/dev/null || stat -f %m "$1" 2>/dev/null || echo 0; }

host_triple() { (cd "$REPO" && rustc -vV) | sed -n 's/^host: //p'; }

cargo_home() {
  local h="${CARGO_HOME:-$HOME/.cargo}"
  case $h in /*) ;; *) h="$PWD/$h" ;; esac
  printf '%s\n' "${h%/}"
}

key() {
  local rustc_ver lock_hash host home_hash
  rustc_ver="$(cd "$REPO" && rustc -V | awk '{print $2}')"
  host="$(host_triple)"
  [[ -n "$rustc_ver" && -n "$host" ]] || return 1
  home_hash="$(printf '%s' "$(cargo_home)" | sha256_stdin | cut -c1-8)"
  # Hash only third-party entries (those with a `source`): a release bumps
  # the workspace versions in Cargo.lock, which must not change the key.
  lock_hash="$(awk '
    /^\[\[package\]\]/ { if (blk != "" && ext) printf "%s", blk; blk = ""; ext = 0 }
    { blk = blk $0 "\n" }
    /^source = / { ext = 1 }
    END { if (blk != "" && ext) printf "%s", blk }
  ' "$REPO/Cargo.lock" | sha256_stdin | cut -c1-16)"
  printf 'dev-cache-%s-%s-%s-%s\n' "$host" "$rustc_ver" "$home_hash" "$lock_hash"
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
  tgt="$(cargo_dirs | sed -n 1p)"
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
  # COPYFILE_DISABLE: macOS tar would add ._ AppleDouble files.
  COPYFILE_DISABLE=1 tar -C "$tgt" -cf "$tarball" "${members[@]}" .rustc_info.json dev-cache.commit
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
    size_bytes="$(file_size "$f")"
    ((size_bytes <= max_bytes)) || die "$f is $size_bytes bytes, over the 1.8 GiB budget: split into two assets (third-party, hoocode) or drop the clippy units"
  done
  (cd "$outdir" && sha256_line "$k.tar.gz" >"$k.tar.gz.sha256")
  if [[ -n "$out" ]]; then
    (cd "$outdir" && sha256_line "$k.tar.zst" >"$k.tar.zst.sha256")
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
  [[ "$(awk 'NR == 1 { print $1; exit }' "$dir/$base.sha256")" == "$(sha256_stdin <"$dir/$base")" ]] ||
    { echo "dev_cache: sha256 mismatch for $file" >&2; return 1; }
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
      tee >(sha256_stdin >"$tmp/got") >(wc -c | tr -d ' ' >"$tmp/bytes") |
      zstd -q -d -c | tar -C "$tgt" -xf -
    st=("${PIPESTATUS[@]}")
  else
    curl -fsSL --retry 2 --max-time 600 "$RELEASE_URL/$name" |
      tee >(sha256_stdin >"$tmp/got") >(wc -c | tr -d ' ' >"$tmp/bytes") |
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
    packed="$(file_mtime "$tgt/dev-cache.commit")"
  fi
  [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || sha=""
  if [[ -n "$sha" ]]; then
    s7="${sha:0:7}"
    # 7>&- 8>&-: git (and a gc it might leave running) must not inherit
    # cargo's locks.
    if git -C "$REPO" cat-file -e "$sha^{commit}" 2>/dev/null 7>&- 8>&-; then
      avail=1
    elif [[ "$(git -C "$REPO" rev-parse --is-shallow-repository 2>/dev/null 7>&- 8>&-)" == "true" ]]; then
      # --depth only in a shallow clone: in a full clone it would make it shallow.
      GIT_TERMINAL_PROMPT=0 git -C "$REPO" -c gc.autoDetach=false -c maintenance.auto=false \
        fetch -q --depth=1 origin "$sha" 2>/dev/null 7>&- 8>&- && avail=1
    else
      GIT_TERMINAL_PROMPT=0 git -C "$REPO" -c gc.autoDetach=false -c maintenance.auto=false \
        fetch -q origin "$sha" 2>/dev/null 7>&- 8>&- && avail=1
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
  local tgt art dirs k tmp start secs size name bytes
  dirs="$(cargo_dirs)"
  tgt="$(printf '%s\n' "$dirs" | sed -n 1p)"
  art="$(printf '%s\n' "$dirs" | sed -n 2p)"
  if has_units "$tgt"; then
    return 0
  fi
  if other_units "$tgt"; then
    echo "dev_cache: skipped, $tgt holds units outside debug/ that the mtime step could make look fresh"
    return 0
  fi
  if ! k="$(key 2>/dev/null)"; then
    echo "dev_cache: miss (no rustc), building from source"
    return 0
  fi
  # zstd is smaller and faster to unpack; gzip is always published, zstd only
  # where the builder has it, so gzip is the fallback.
  local -a names=("$k.tar.gz")
  command -v zstd >/dev/null 2>&1 && names=("$k.tar.zst" "$k.tar.gz")
  if ! tmp="$(mktemp -d 2>/dev/null)"; then
    echo "dev_cache: miss $k (no temp dir), building from source"
    return 0
  fi
  start="$(date +%s)"
  # Hold cargo's build and artifact locks while the target is being filled, so
  # a cargo command started meanwhile waits ("Blocking waiting for file lock").
  # A build already running (rust-analyzer, say) gets 30 s, then this is a miss.
  mkdir -p "$tgt/debug" "$art/debug" 2>/dev/null || true
  if ! exec 7>"$tgt/debug/.cargo-build-lock" 8>"$art/debug/.cargo-lock" || ! lock_fds 7 8; then
    exec 7>&- 8>&- 2>/dev/null || true
    rm -rf "$tmp"
    echo "dev_cache: miss $k (cargo's lock is busy), building from source"
    return 0
  fi
  # A build that held the locks first may have filled the target: keep it.
  if has_units "$tgt"; then
    exec 7>&- 8>&- 2>/dev/null || true
    rm -rf "$tmp"
    return 0
  fi
  local got=""
  for name in "${names[@]}"; do
    if fetch_asset "$name" "$tmp" "$tgt" 2>/dev/null; then
      got="$name"
      break
    fi
  done
  if [[ -n "$got" ]]; then
    secs=$(($(date +%s) - start))
    bytes="$(cat "$tmp/bytes")"
    size="$(awk -v b="$bytes" 'BEGIN { printf "%.1fM", b / 1048576 }')"
    set_mtimes "$tgt" "$k" " ($got, $size, ${secs}s)" || true
  else
    echo "dev_cache: miss $k, building from source"
  fi
  rm -rf "$tmp"
  exec 7>&- 8>&- 2>/dev/null || true
  return 0
}

# Runs "$@", killing it after $1 seconds (returns 124). macOS has no timeout(1).
with_timeout() {
  local limit="$1" pid start=$SECONDS
  shift
  "$@" &
  pid=$!
  while kill -0 "$pid" 2>/dev/null; do
    if ((SECONDS - start >= limit)); then
      kill "$pid" 2>/dev/null || true
      sleep 1
      kill -9 "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      echo "dev_cache: timed out after ${limit}s" >&2
      return 124
    fi
    sleep 1
  done
  wait "$pid"
}

# Deletes the assets of release $2 (repo $1) named $3, except asset id $4.
delete_named() {
  local repo="$1" rel_id="$2" name="$3" keep="${4:-}" ids id
  ids="$(with_timeout 60 gh api --paginate "repos/$repo/releases/$rel_id/assets" \
    --jq ".[] | select(.name == \"$name\") | .id")" || return 1
  for id in $ids; do
    [[ "$id" == "$keep" ]] && continue
    with_timeout 60 gh api -X DELETE "repos/$repo/releases/assets/$id" || return 1
  done
}

# Uploads file $3 to release $2 (repo $1) as asset $4 and prints the asset id.
# Up to 3 attempts; a failed one can leave a partial asset of that name, which
# is deleted before the next.
upload_asset() {
  local repo="$1" rel_id="$2" file="$3" name="$4" try id
  for try in 1 2 3; do
    if delete_named "$repo" "$rel_id" "$name" &&
      id="$(with_timeout "${HOOCODE_DEVCACHE_UPLOAD_TIMEOUT:-300}" \
        gh api -X POST -H "Content-Type: application/octet-stream" \
        "https://uploads.github.com/repos/$repo/releases/$rel_id/assets?name=$name" \
        --input "$file" --jq .id)" && [[ -n "$id" ]]; then
      printf '%s\n' "$id"
      return 0
    fi
    echo "dev_cache: upload of $name failed (attempt $try of 3)" >&2
    sleep $((try * 5))
  done
  return 1
}

# Replaces asset $3 of release $2 (repo $1) with the uploaded asset id $4:
# deletes the old one, then renames. Up to 3 attempts.
swap_asset() {
  local repo="$1" rel_id="$2" name="$3" id="$4" try
  for try in 1 2 3; do
    if delete_named "$repo" "$rel_id" "$name" "$id" &&
      with_timeout 60 gh api -X PATCH "repos/$repo/releases/assets/$id" -f name="$name" >/dev/null; then
      return 0
    fi
    echo "dev_cache: replacing $name failed (attempt $try of 3)" >&2
    sleep $((try * 5))
  done
  return 1
}

# CI only. Uploads <outdir>/<key>.tar.* (from pack) to the `dev-cache`
# prerelease, replacing assets of the same name; deletes this host's assets
# beyond the newest 12 (3 keys x zst and gz with their sums); sets this host's
# line "<host>: <key> built from <commit>" in the release notes. Each host
# prunes only its own assets, so the Linux and macOS jobs can run together.
cmd_publish() {
  local outdir="${1:?usage: dev_cache.sh publish <outdir>}"
  local repo="${GITHUB_REPOSITORY:-kolisachint/hoocode}" tag=dev-cache
  local k host home commit rel_id f name id body
  k="$(key)" || die "cannot compute the key"
  host="$(host_triple)"
  # One slot per host and CARGO_HOME: the cloud and the Linux laptop share a
  # host triple but not a CARGO_HOME, so each prunes only its own assets.
  home="$(printf '%s' "$(cargo_home)" | sha256_stdin | cut -c1-8)"
  commit="$(git -C "$REPO" rev-parse HEAD)"
  ls "$outdir/$k".tar.* >/dev/null 2>&1 || die "no $outdir/$k.tar.* to publish"
  if ! gh api "repos/$repo/releases/tags/$tag" >/dev/null 2>&1; then
    # The other host's job may create it at the same time: ignore that failure.
    gh api -X POST "repos/$repo/releases" -f tag_name="$tag" -f target_commitish=main \
      -f name="$tag" -f body='Prebuilt dev cache. Not a release.' -F prerelease=true >/dev/null || true
  fi
  rel_id="$(gh api "repos/$repo/releases/tags/$tag" --jq .id)" || die "no $tag release"
  # Temporary names start with "tmp-", so neither fetch (exact names) nor the
  # prune below (names starting "dev-cache-<host>-") sees them. First remove
  # what a killed run of this slot left.
  local ids prefix="tmp-"
  ids="$(with_timeout 60 gh api --paginate "repos/$repo/releases/$rel_id/assets" \
    --jq ".[] | select((.name | startswith(\"${prefix}dev-cache-$host-\")) and (.name | contains(\"-$home-\"))) | .id")" ||
    die "cannot list the assets"
  for id in $ids; do
    with_timeout 60 gh api -X DELETE "repos/$repo/releases/assets/$id" || true
  done
  # Upload everything before touching the old assets, so a hung or failed upload
  # leaves them in place. Archives first, their sums last.
  local -a files new_ids
  for f in "$outdir/$k".tar.*; do
    [[ "$f" == *.sha256 ]] || files+=("$f")
  done
  for f in "$outdir/$k".tar.*.sha256; do
    [[ -f "$f" ]] && files+=("$f")
  done
  for f in "${files[@]}"; do
    name="$(basename "$f")"
    id="$(upload_asset "$repo" "$rel_id" "$f" "$prefix$name")" || die "cannot upload $name"
    new_ids+=("$id")
  done
  local i
  for ((i = 0; i < ${#files[@]}; i++)); do
    name="$(basename "${files[i]}")"
    swap_asset "$repo" "$rel_id" "$name" "${new_ids[i]}" || die "cannot replace $name"
  done
  gh api --paginate "repos/$repo/releases/$rel_id/assets" \
    --jq ".[] | select((.name | startswith(\"dev-cache-$host-\")) and (.name | contains(\"-$home-\"))) | [.created_at, .id] | @tsv" |
    sort -r | tail -n +13 | cut -f2 |
    while read -r id; do
      gh api -X DELETE "repos/$repo/releases/assets/$id"
    done
  # Release notes: a header line, then one line per slot (host and CARGO_HOME
  # hash). Another slot's job may write at the same time, so check the line
  # afterwards and retry.
  local line="$host $home: $k built from $commit" try
  for try in 1 2 3 4 5; do
    body="$(gh api "repos/$repo/releases/$rel_id" --jq '.body // ""' | tr -d '\r' |
      awk -v h="$host $home: " 'index($0, h) != 1 && $0 ~ /^[a-z0-9_]+-[a-z0-9_]+-[a-z0-9_]+(-[a-z0-9_]+)? [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]: /')"
    body="$(printf '%s\n%s\n' "$body" "$line" | sed '/^$/d' | sort)"
    gh api -X PATCH "repos/$repo/releases/$rel_id" \
      -f body="$(printf 'Prebuilt dev cache. Not a release. Latest key per host:\n\n%s\n' "$body")" >/dev/null
    sleep $((try * 3))
    gh api "repos/$repo/releases/$rel_id" --jq '.body // ""' | tr -d '\r' | grep -qxF "$line" && break
  done
  echo "dev_cache: published $k from $commit"
}

case "${1:-}" in
  key) key ;;
  pack) shift; cmd_pack "$@" ;;
  unpack) shift; cmd_unpack "$@" ;;
  fetch) cmd_fetch || true ;;
  publish) shift; cmd_publish "$@" ;;
  mtimes) set_mtimes "$(cargo_dirs | sed -n 1p)" "$(key 2>/dev/null || echo unknown)" ;;
  *) die "usage: dev_cache.sh {key|pack <outdir>|publish <outdir>|unpack <file> <targetdir>|fetch|mtimes}" ;;
esac
