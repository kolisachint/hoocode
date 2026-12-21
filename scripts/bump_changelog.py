#!/usr/bin/env python3
"""Move the ``[Unreleased]`` entries into a new version section.

At release time ``release.yml`` calls this right after
``scripts/bump_versions.py`` computes the new version. The body under
``## [Unreleased]`` moves under a new ``## [<version>] - <date>`` heading
directly below it, and ``[Unreleased]`` is left empty for the next cycle.
With no entries it is a no-op; if the version heading already exists it
exits non-zero without writing anything.

Usage: python3 scripts/bump_changelog.py <version> <YYYY-MM-DD>
       python3 scripts/bump_changelog.py --self-test
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CHANGELOG = REPO_ROOT / "CHANGELOG.md"

VERSION_RE = re.compile(r"\d+\.\d+\.\d+")
DATE_RE = re.compile(r"\d{4}-\d{2}-\d{2}")
UNRELEASED = "## [Unreleased]"


class ChangelogError(ValueError):
    pass


def _version_heading_re(version: str) -> re.Pattern[str]:
    return re.compile(rf"^##\s+\[?{re.escape(version)}\]?(?:\s|$)")


def move_unreleased(text: str, version: str, date: str) -> str:
    """Return `text` with the `[Unreleased]` body under a new heading.

    Returns `text` unchanged when `[Unreleased]` has no entries (before
    checking whether the version heading already exists). Raises
    `ChangelogError` when the version heading already exists and `[Unreleased]`
    has entries, or the file has no `[Unreleased]` section.
    """
    version = version[1:] if version.startswith("v") else version
    if not VERSION_RE.fullmatch(version):
        raise ChangelogError(f"Cannot parse version: {version!r}")
    if not DATE_RE.fullmatch(date):
        raise ChangelogError(f"Cannot parse date: {date!r}")

    lines = text.splitlines()
    start = next(
        (i for i, line in enumerate(lines) if line.rstrip() == UNRELEASED),
        None,
    )
    if start is None:
        raise ChangelogError("Changelog has no [Unreleased] section")
    end = next(
        (i for i in range(start + 1, len(lines)) if lines[i].startswith("## ")),
        len(lines),
    )

    body = lines[start + 1 : end]
    while body and not body[0].strip():
        body = body[1:]
    while body and not body[-1].strip():
        body = body[:-1]
    if not body:
        return text

    if any(_version_heading_re(version).match(line) for line in lines):
        raise ChangelogError(f"Changelog already has a [{version}] section")

    tail = lines[end:]
    out = (
        lines[: start + 1]
        + ["", f"## [{version}] - {date}", ""]
        + body
        + ([""] if tail else [])
        + tail
    )
    result = "\n".join(out)
    if text.endswith("\n"):
        result += "\n"
    return result


def bump_changelog(path: Path, version: str, date: str) -> bool:
    """Move `[Unreleased]` in the file at `path`; True if it changed."""
    text = path.read_text()
    new_text = move_unreleased(text, version, date)
    if new_text == text:
        return False
    path.write_text(new_text)
    return True


def _self_test() -> int:
    failures: list[str] = []

    def check(name: str, condition: bool) -> None:
        if not condition:
            failures.append(name)

    sample = (
        "# Changelog\n\n## [Unreleased]\n\n"
        "### Fixed: something (2026-12-21)\n- **A fix.** Details.\n\n"
        "### Added: a feature (2026-12-21)\n- **A feature.** Details.\n\n"
        "## [1.0.0] - 2026-12-03\n\n### Changed: first\n- **Old.**\n"
    )
    moved = move_unreleased(sample, "1.0.1", "2026-12-22")
    check(
        "move",
        moved
        == "# Changelog\n\n## [Unreleased]\n\n## [1.0.1] - 2026-12-22\n\n"
        "### Fixed: something (2026-12-21)\n- **A fix.** Details.\n\n"
        "### Added: a feature (2026-12-21)\n- **A feature.** Details.\n\n"
        "## [1.0.0] - 2026-12-03\n\n### Changed: first\n- **Old.**\n",
    )
    check(
        "move at end of file",
        move_unreleased("## [Unreleased]\n\n- wip\n", "2.0.0", "2027-01-01")
        == "## [Unreleased]\n\n## [2.0.0] - 2027-01-01\n\n- wip\n",
    )

    empty = "# Changelog\n\n## [Unreleased]\n\n## [1.0.0] - 2026-12-03\n"
    check("no-op", move_unreleased(empty, "1.0.1", "2026-12-22") == empty)
    check(
        "empty no-op before duplicate check",
        move_unreleased(empty, "1.0.0", "2026-12-22") == empty,
    )
    check(
        "empty heading with trailing whitespace",
        move_unreleased(
            "## [Unreleased]   \n\n## [1.0.0] - 2026-12-03\n", "1.0.0", "2026-12-22"
        )
        == "## [Unreleased]   \n\n## [1.0.0] - 2026-12-03\n",
    )
    check(
        "heading with trailing whitespace moves",
        move_unreleased("## [Unreleased]   \n\n- wip\n", "2.0.0", "2027-01-01")
        == "## [Unreleased]   \n\n## [2.0.0] - 2027-01-01\n\n- wip\n",
    )

    try:
        move_unreleased(sample, "1.0.0", "2026-12-22")
        check("duplicate rejected", False)
    except ChangelogError:
        check("duplicate rejected", True)

    try:
        move_unreleased("# Changelog\n\n## [1.0.0] - 2026-12-03\n", "1.0.1", "2026-12-22")
        check("missing Unreleased rejected", False)
    except ChangelogError:
        check("missing Unreleased rejected", True)

    # File-level behaviour, plus the CLI exit codes on copies of the file.
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "CHANGELOG.md"
        path.write_text(sample)
        check("file move", bump_changelog(path, "1.0.1", "2026-12-22"))
        check("file move content", "## [1.0.1] - 2026-12-22" in path.read_text())
        check("file no-op after move", not bump_changelog(path, "1.0.2", "2026-12-23"))

        # The file now has an empty [Unreleased] and a [1.0.1] heading: the
        # empty body wins, so the duplicate version is a no-op, exit zero.
        env = {**os.environ, "HOOCODE_CHANGELOG_PATH": str(path)}
        noop = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), "1.0.1", "2026-12-22"],
            capture_output=True,
            text=True,
            env=env,
        )
        check("cli empty no-op exits zero despite duplicate", noop.returncode == 0)

        dup_path = Path(tmp) / "DUP.md"
        dup_path.write_text(sample)
        dup_env = {**os.environ, "HOOCODE_CHANGELOG_PATH": str(dup_path)}
        dup = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), "1.0.0", "2026-12-22"],
            capture_output=True,
            text=True,
            env=dup_env,
        )
        check("cli duplicate exits non-zero", dup.returncode != 0)
        spaced_path = Path(tmp) / "SPACED.md"
        spaced_path.write_text("## [Unreleased]   \n\n- wip\n")
        spaced_env = {**os.environ, "HOOCODE_CHANGELOG_PATH": str(spaced_path)}
        spaced = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), "2.0.0", "2027-01-01"],
            capture_output=True,
            text=True,
            env=spaced_env,
        )
        check(
            "cli trailing whitespace on heading moves",
            spaced.returncode == 0
            and "## [2.0.0] - 2027-01-01" in spaced_path.read_text(),
        )

    if failures:
        print(f"bump_changelog self-test FAILED: {failures}", file=sys.stderr)
        return 1
    print("bump_changelog self-test passed")
    return 0


def main() -> int:
    if len(sys.argv) == 2 and sys.argv[1] == "--self-test":
        return _self_test()
    if len(sys.argv) != 3:
        print(
            "Usage: python3 scripts/bump_changelog.py <version> <YYYY-MM-DD>",
            file=sys.stderr,
        )
        return 1
    version, date = sys.argv[1], sys.argv[2]
    path = Path(os.environ.get("HOOCODE_CHANGELOG_PATH", CHANGELOG))
    try:
        changed = bump_changelog(path, version, date)
    except (ChangelogError, OSError) as error:
        print(f"bump_changelog: {error}", file=sys.stderr)
        return 1
    if changed:
        print(f"Moved [Unreleased] into [{version}] - {date}")
    else:
        print("[Unreleased] is empty; nothing to move")
    return 0


if __name__ == "__main__":
    sys.exit(main())
