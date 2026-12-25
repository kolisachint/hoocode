# hoocode (Rust)

hoocode (Rust) fully replaces the TypeScript hoocode-ts (decided 2026-10-10). No TS
reference, pin, shim or parity checks remain; don't ask about TS parity.

- The TS→Rust migration is finished; its records were removed 2026-11-06 (git history keeps them).
- **Disk (2026-10-10):** dev builds have `debug = false`. At session start run
  `scripts/dev/prune_target.sh --apply --if-over 15` without asking. It keeps current
  builds and deletes stale units (older than 3 days, old `cortex*` names) and an
  oversized incremental cache. Never `cargo clean` unless the user asks.
  Outside Claude Code (no SessionStart hook), also run `scripts/dev/ensure_toolchain.sh` and `scripts/dev/warm_up.sh`.
- Build, CI, tests, release and naming rules: the Engineering part of `docs/design/README.md`.
- Done = `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo nextest run -p <touched crates>`. CI runs the full workspace. Component goldens run in nextest (`UPDATE_GOLDENS=1` accepts them). Screen goldens (about 10 key screens, `scripts/tui/goldens.py`) are a pre-release check, not per change.

- **MIT only.** Never copy code, schemas or generated types from non-MIT projects (e.g.
  `../codex`, Apache-2.0) into this repo. Running such tools in tests is fine.
- **Design docs (2026-11-06; `plugins.md` added 2026-11-17):** seven flat files in `docs/design/`: `README.md` (how we work,
  standards, engineering), `roadmap.md` (the one plan), `runtime.md`, `agent.md`,
  `plugins.md`, `subagents.md`, `tui.md`. No sub-folders and no dated decision pages: record a decision as
  a dated row in the area doc's Decisions table. A design session changes docs only.
- **TUI colours (2026-11-11):** what each colour token means is in
  `crates/hoocode-code-tui-theme/color-semantics.json` (machine-readable, checked by
  `tests/it/color_semantics.rs`). Read it before choosing a colour in TUI code; use tokens only.
- **Handover:** `docs/backlog.md` says what the last session did, checked and left. Unfinished work is kept as patches in `docs/wip/`. The plan
  is still `docs/design/roadmap.md`.
- **What to build next:** `docs/design/roadmap.md`. When the user asks to proceed or
  implement, ask which roadmap item first (recommendation: the top of "Next").
- **TUI work is done by Haiku subagents** (user, 2026-10-09): review, implement and test.
  The main session orchestrates, briefs and merges. TUI rules: `docs/design/tui.md`.
- **User docs:** `docs/user/` is the website's /hoocode pages, copied from each release
  tag. When a change alters a flag, command, path or install route, update the page in
  the same commit.
- **Maps:** `docs/maps/packages.md` (crates) and `docs/maps/ui.md` (screen, pickers, slash
  commands). Read them to find code; update them in the same commit as any crate, screen
  or command change.

- **Agent loop rules:**
  - After an edit: `cargo check -p <crate> --message-format=short`. Build only to run tests.
  - Lints: run `cargo clippy --fix --allow-dirty -p <crate>` first, then fix the rest by hand.
  - New integration tests go in `crates/<crate>/tests/it/<name>.rs`, registered in `tests/it/main.rs`.
  - Prefer owned types, `Arc` and `.clone()` over lifetimes in structs. Plain `async fn`
    (including in traits); avoid hand-written futures and deep combinator chains.
  - Errors: follow the existing hand-written error enums; don't add `anyhow`/`thiserror`.
  - New dependency: check the resolved version in `Cargo.lock`, and read the API from
    `cargo doc` / the source for that exact version, not from memory.
- Naming (2026-10-08, `docs/design/README.md` Engineering): everything is named hoocode
  (crates `hoocode-*`, binary `hoocode`, data in `~/.hoocode`, `HOOCODE_` env only). Don't
  add new `cortex` names (`scripts/ci/no_cortex.sh`).

Commands:

```bash
cargo nextest run --workspace                      # or cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
scripts/eval/subagent_evals.py --include-slow # subagent reliability evals (real binary + mock LLM)
python3 scripts/ci/check_dep_firewall.py           # only matters when deps change
python3 scripts/tui/goldens.py check all           # screen goldens, pre-release only (tmux, ~10 scenarios); reports in target/tui-goldens/
python3 scripts/tui/goldens.py update <scenario>   # accept a deliberate screen change
```
