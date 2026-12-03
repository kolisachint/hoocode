#!/usr/bin/env bash
# Prebuilt dev dependency cache (EN-16, docs/design/README.md Engineering).
#
# Third-party units compiled in CI are packed as a GitHub prerelease asset
# (`dev-cache`) and unpacked at cloud session start, so a session compiles
# only hoocode-* crates. Keyed by rustc version and Cargo.lock.
#
# Subcommands:
#   key                      print dev-cache-<rustc version>-<Cargo.lock sha256, 16 hex>
#   pack <outdir>            write <outdir>/<key>.tar.zst and <key>.tar.gz, each with a
#                            .sha256, from the target dir. The gzip copy serves
#                            sessions without zstd (the cloud image has none)
#   unpack <file> <target>   verify the sha256 next to <file>, then extract into <target>
#   fetch                    session start: download and unpack the matching asset.
#                            Always exits 0. Prints one line: hit or miss.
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

cmd_pack() {
  local outdir="${1:?usage: dev_cache.sh pack <outdir>}"
  local tgt k out tmp
  tgt="$(target_dir)"
  [[ -d "$tgt/debug/deps" ]] || die "no $tgt/debug/deps to pack"
  command -v zstd >/dev/null 2>&1 || die "zstd is not installed"
  k="$(key)"
  mkdir -p "$outdir"
  local tarball="$outdir/$k.tar" gz excludes max_bytes size_bytes
  # Workspace units change daily and are left out; the rest of the dependency
  # graph is kept. Names come from cargo metadata: package names (build and
  # .fingerprint dirs) and target names (deps files, e.g. the `it` test
  # binaries and the `models-sync` bin), each with `-` and `_` spellings.
  excludes="$outdir/excludes.txt"
  (cd "$REPO" && cargo metadata --no-deps --format-version 1 --locked) | python3 -c '
import json, sys
names = set()
for p in json.load(sys.stdin)["packages"]:
    names.add(p["name"])
    names.update(t["name"] for t in p["targets"])
out = set()
for n in names:
    for v in {n, n.replace("-", "_")}:
        out.update({"debug/deps/%s-*" % v, "debug/deps/lib%s-*" % v,
                    "debug/build/%s-*" % v, "debug/.fingerprint/%s-*" % v})
out.update({"debug/deps/hoocode*", "debug/deps/libhoocode*", "debug/build/hoocode*", "debug/.fingerprint/hoocode*"})
print("\n".join(sorted(out)))
' >"$excludes"
  tar -C "$tgt" -cf "$tarball" -X "$excludes" \
    debug/deps debug/build debug/.fingerprint .rustc_info.json
  rm -f "$excludes"
  out="$outdir/$k.tar.zst"
  zstd -q -T0 -10 -f -o "$out.partial" "$tarball"
  mv -f "$out.partial" "$out"
  gz="gzip"
  command -v pigz >/dev/null 2>&1 && gz="pigz"
  "$gz" -6 -c "$tarball" >"$outdir/$k.tar.gz.partial"
  mv -f "$outdir/$k.tar.gz.partial" "$outdir/$k.tar.gz"
  rm -f "$tarball"
  # GitHub's asset limit is 2 GiB; fail well below it.
  max_bytes=$((1800 * 1024 * 1024))
  for f in "$out" "$outdir/$k.tar.gz"; do
    size_bytes="$(stat -c %s "$f")"
    ((size_bytes <= max_bytes)) || die "$f is $size_bytes bytes, over the 1.8 GiB budget"
  done
  (cd "$outdir" && sha256sum "$k.tar.zst" >"$k.tar.zst.sha256" && sha256sum "$k.tar.gz" >"$k.tar.gz.sha256")
  echo "dev_cache: packed $out ($(du -h "$out" | cut -f1)) and $k.tar.gz ($(du -h "$outdir/$k.tar.gz" | cut -f1))"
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
    rm -rf "$tgt/debug/deps" "$tgt/debug/build" "$tgt/debug/.fingerprint"
    return 1
  }
}

cmd_fetch() {
  [[ "${HOOCODE_DEVCACHE:-1}" == "0" ]] && return 0
  local tgt k tmp start secs size name
  tgt="$(target_dir)"
  if [[ -d "$tgt/debug/deps" && -n "$(ls -A "$tgt/debug/deps" 2>/dev/null)" ]]; then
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
    echo "dev_cache: hit $name ($size, ${secs}s)"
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
  *) die "usage: dev_cache.sh {key|pack <outdir>|unpack <file> <targetdir>|fetch}" ;;
esac
