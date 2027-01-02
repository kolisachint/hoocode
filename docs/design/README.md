# Design docs

Status (2026-12-03): Start here. Seven area docs, one plan. Engineering rules below are in force. Open items: EN-1 to EN-31. The build speed plan (EN-16 to EN-31) is the user's priority.

## What hoocode is and how these docs work

hoocode is a coding agent for the terminal: a Rust CLI with a full-screen TUI, print and JSON modes, an rpc mode and an app server. These docs say what is built, what to build next, and the rules that must hold. Each area doc holds its principles, a short "How it works", its decisions and its open items.

| File | Covers | Read it for |
|---|---|---|
| `README.md` (this file) | How we work, design philosophy, standards, engineering: build, CI, tests, release, naming, licence | The rules and the build |
| [roadmap.md](roadmap.md) | The one plan: built summary per area, next steps in order, deferred items with triggers, not doing | What to build next |
| [runtime.md](runtime.md) | Concurrency, lanes, caps, memory limits, reliability, performance | Threads, limits, speed |
| [agent.md](agent.md) | Agent loop and tools, models, scheduler and `/loop`, extras, web tools, DocSearch, MCP, skills, extensions, app server and rpc | The agent and its integrations |
| [plugins.md](plugins.md) | Plugins and extensions: package format, internal (WASM) and external (MCP) tiers, host contract, trust, distribution | Plugins and extensions |
| [subagents.md](subagents.md) | Subagents, orchestration, evals | Child agents |
| [tui.md](tui.md) | TUI: declutter (the current look), screen anatomy, themes, keybindings | The terminal UI |
| [../maps/packages.md](../maps/packages.md) | Crate map | Where code lives |
| [../maps/ui.md](../maps/ui.md) | Screens, pickers, slash commands | Where UI code lives |
| [../user/](../user/) | User pages: flags, commands, paths, install | What users see |

Rules for these docs:

- **Design first.** A design session changes docs only. No code until the design is agreed.
- **Decisions go in the area doc.** Add a dated row to its Decisions table. There are no dated decision pages. Remove a row when it stops holding.
- **Ask before you build.** When the user asks to implement, ask which roadmap item to start with first.
- **Code wins.** Where a doc and the code disagree, the code is what is built. Record the built behaviour as the decision.
- **Maps and user docs move with the code.** Change `docs/maps/` and `docs/user/` in the same commit as any crate, screen, command, flag, path or install change.

## How we work (user preferences)

- **Recommendation first.** Put open questions to the user as choices, recommended option first. Give the trade-offs and the risk each answer creates.
- **Standards first, no bloat.** Prefer open standards (see the table below). Use a vendor format only where the standard cannot cover it. Build for where the standards are going, not for legacy. Example: drop deprecated MCP transports.
- **Reliability before features.**
- **Never drop an idea to narrow scope. Tier it** as Now, Next or Later, each with its trigger. Verified non-issues go in Not doing, with the reason.
- **No new always-on token cost.** A tool that adds a schema is opt-in, or appears only when used.
- **Licences: MIT only for copied code.** Never copy code, schemas or generated types from non-MIT projects (for example `../codex`, Apache-2.0). Running such tools in tests is fine. Depending on a permissively licensed crate is fine. The user's own repos (`webtools`, `embeddingsearchtools`, `voicetools`, `hooteams`, `drawio-canvas`) are MIT and fair to use.
- **TUI work is done by Haiku subagents** (user, 2026-10-09). The main session briefs, checks and merges. Haiku subagents review, implement and test. Visual review is a text grid plus a style legend. Use a PNG only for a changed or uncertain screen.
- **Style.** Plain words. Short sentences. Tables over prose. No history or background essays (git keeps old drafts). No marketing.

Area doc template:

```
# <Area>
Status (YYYY-MM-DD): one or two lines.
## Principles   durable rules and invariants, with real numbers and names
## How it works what is built: terse facts, crates, files, config keys, formats
## Decisions    table Date | Decision; only decisions still in force
## Open         table ID | Item | Size | Trigger or gate | Design notes
## Not doing    one bullet list
```

Sizes: S is about a session, M a few, L many. Open IDs use the area prefix (EN- here).

## Standards

| Standard | State | Used in |
|---|---|---|
| MCP (AAIF), spec 2026-07-28 | Stateless, `server/discover`, multi round-trip input, extensions. Deprecated: HTTP+SSE, Roots, Sampling, Logging, Dynamic Client Registration. The client is built on rmcp, the official SDK | agent.md |
| MCP Apps and Tasks extensions (AAIF) | Official. Deferred, not used | roadmap.md (only if needed) |
| MCP Skills extension (AAIF) | Dropped 2026-10-08 | not used |
| Agent Plugins 1.0.0 (agent-plugins.org) | Published 2026-08-06: `plugin.json`, `skills/`, `mcp.json`. hoocode writes Agent Plugins only; it reads Claude plugin formats and `marketplace.json` too. 1.1 working draft adds portable hooks (PL-14) | plugins.md |
| WASI 0.2 and the component model (Bytecode Alliance) | Pinned to 0.2 (p2); 0.3 adds async | plugins.md |
| Agent Skills (agentskills.io) | `SKILL.md` frontmatter rules | agent.md |
| AGENTS.md (AAIF) | Supported | agent.md |
| A2A (AAIF) v1.0 | No local or stdio story | not used |

## Engineering

Status (2026-12-03): Built: the done bar, the CI jobs and guards, the release pipeline and four shipped channels. Build speed plan (EN-16 to EN-30): P0, P1 and most of P2 to P4 built 2026-12-03; EN-18, EN-19 and EN-22 are blocked or need a design; EN-25 and EN-30 wait on their gates. EN-31 (hoocode units in `dev-cache`, plus a Mac cache) built 2026-12-03. Open: EN-1 to EN-31 below.

### Principles

- **Each step ends green.** After each step, `cargo fmt --all`, clippy with `-D warnings`, and nextest for the touched crates all pass. Steps are small, atomic and revertable.
- **Volatility isolation.** Volatile third-party crates are used only by the adapter crates listed in `scripts/ci/dep-firewall.json`. Adapters expose hoocode-owned types. The `firewall` CI job enforces it. Upgrading or swapping one of them touches only the listed crates. Never add to the `pending` list without a task ID.
- **Scope rule.** Keep what the standards cover and what is used. Drop vendor-only extras and code nothing calls.
- **One name: hoocode.** Crates are `hoocode-*`, the binary is `hoocode`, the user data is `~/.hoocode`, and project data is `<repo>/.hoocode/`. Environment variables use the `HOOCODE_` prefix only, with no aliases. Do not bring back the pre-rename app name: `scripts/ci/no_cortex.sh` fails the `guards` job.
- **Agents read `.agents`.** Read skills, commands, agents, AGENTS.md and MCP config from `~/.agents` and `<project>/.agents`. Write nothing there except `<project>/.agents/scheduled_tasks.json`.
- **Lockstep versions.** Every crate inherits the workspace version (`version.workspace = true`). A release bumps it once.
- **Errors are hand-written enums** that implement `std::error::Error`. No `anyhow`, no `thiserror`.
- **Code style.** Owned types, `Arc` and `.clone()` over lifetimes in structs. Plain `async fn`, also in traits. Avoid hand-written futures and deep combinator chains.
- **New dependency.** Check the resolved version in `Cargo.lock`. Read the API from `cargo doc` or the source of that exact version, not from memory.
- **Panics on user or model input are bugs.** Slice text through `text_slice` (`crates/hoocode-tui-util`). Rewrite only the `unwrap`s reachable from input.
- **macOS is a supported dev platform.** Its test failures are bugs.
- **Flaky tests are fixed, never quarantined.** Wait on final content, not on fixed quiet periods.
- **Measure before tuning.** Speed work starts with a measurement. Record numbers with the date and the change that moved them.
- **Disk.** Prune `target/` at session start. Never `cargo clean` unless the user asks.

### How it works

**Done bar and agent loop**

- Done means: `cargo fmt --all`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo nextest run -p <touched crates>`. CI runs the full workspace.
- After an edit: `cargo check -p <crate> --message-format=short`. Build only to run tests.
- Lints: run `cargo clippy --fix --allow-dirty -p <crate>` first, then fix the rest by hand.
- Integration tests live in `crates/<crate>/tests/it/<name>.rs`, registered as `mod <name>;` in `tests/it/main.rs`. Each crate has one `it` test binary. Helpers go in `tests/it/{common,support}/`. The `test-layout` CI job fails on any other `crates/*/tests/*.rs`.
- Doctests: 75 of 76 crates set `doctest = false`. CI runs no doctest step (see EN-6).
- Subagent evals: `python3 scripts/eval/subagent_evals.py --include-slow` (real binary, mock LLM). Run them before a subagent change ships.
- Live tools: `python3 scripts/eval/live_tools.py pages` (real pages and Chrome, mock LLM) and `... model` (real model, needs `OPENCODE_API_KEY`); `scripts/eval/live_screens.sh` drives the switches in tmux. By hand or `live-tools.yml`; never in `ci.yml`.
- Image model checks (by hand, the release check, never in CI): `python3 scripts/live/check_image_models.py` is a dry run that sends nothing. `--spend` really sends one image request per row and uses quota on the account in `~/.hoocode/auth.json`; `--only PROVIDER/ID` checks one row; `--edit` checks editing (rows with `edit: true`). Add a row to `crates/hoocode-ai-models/data/image-models.json`, or set a `true` flag, only after the check passes for it. Models use the stored tokens as they are; open hoocode once to refresh an expired Codex token, then run it again.

**Tests and goldens**

- nextest profiles: `default` retries 2; `ci` retries 0, flags a test every 60 s and kills it after 5 min. Subagent tests retry 3.
- Component goldens run in nextest. `UPDATE_GOLDENS=1` accepts them.
- Screen goldens: about 10 scenarios, `python3 scripts/tui/goldens.py check all` (tmux, mock LLM). This is a pre-release check, not a per-change one. `python3 scripts/tui/goldens.py update <scenario>` accepts a deliberate change. Reports go to `target/tui-goldens/`. CI runs them nightly at 03:17 UTC (`tui-parity.yml`) and by hand.

**Build and profiles**

- The bottleneck is linking and running test binaries, not compiling. The linker is LLD, the Rust default on x86_64 Linux since 1.90.
- `rust-toolchain.toml` pins 1.100.0, so fmt and clippy match CI. `rust-version = "1.95"` in `Cargo.toml` is the MSRV. No CI job checks it (EN-7).
- Dev profile: `debug = false`. For one crate, add `[profile.dev.package.<crate>] debug = "line-tables-only"`. The regex crates (`regex-automata`, `regex-syntax`, `fancy-regex`) build at opt-level 3, because the markdown rules take about 1 s to build unoptimised.
- Release profile: `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "unwind"`. Unwind stays on: `run_blocking` turns a tool panic into an error.
- Environments: cloud sessions are Linux x86_64, 4 vCPU, 15 GB, ephemeral, with a fixed disk. Local is macOS arm64. CI is GitHub-hosted; the repo is public, so runner minutes are free.
- Local macOS setup (manual, once): allow the terminal in Gatekeeper developer mode; exclude `target/` in Spotlight; set rust-analyzer `targetDir = true`; keep the default linker.

**Build speed: baseline (measured 2026-12-03)**

| Measure | Value | How |
|---|---|---|
| Cold dev build of the binary | 150 s wall on 4 vCPU, 557 units, 553 s of unit time. hoocode crates are 112 s of it | `cargo build -p hoocode-code-main --timings`, stable 1.97 (the pinned 1.100.0 had no working cargo in the container) |
| Slowest units | aws-lc-sys build script 51 s; cranelift-codegen 29 s; regex-automata 16 s; wasmtime 14 s; rmcp 12 s; wasmtime-environ 11 s; wasmtime-wasi 10 s; hoocode-code-agent-session 9.5 s; hoocode-code-tui-app 8.2 s | same |
| Critical path | aws-lc-sys → aws-lc-rs → rustls → rustls-platform-verifier → reqwest 0.13 → rmcp → hoocode-agent-mcp → the hoocode chain. About 73 s pass before a hoocode crate on it starts | same |
| Crate graph | 78 crates, 365 internal edges, longest chain 14 crates to `hoocode-code-main`: main → cli → tui-app → tui-selectors → tui-widgets → subagents → permissions → modes → agent-session → agent-compaction → ai-registry → provider-google-gemini-cli → provider-google → ai-stream → ai-types | `crates/*/Cargo.toml` |
| Third-party | 567 `Cargo.lock` entries. Two majors of reqwest (0.12 direct in 12 crates, 0.13 from rmcp), rand, getrandom (three), base64, sha2, hashbrown, pem, syn (2 and 3) | `cargo tree --duplicates` |
| Feature sets | Third-party deps are declared per crate, not in `[workspace.dependencies]`; tokio features differ per crate. A `-p <crate>` build can resolve other features than a workspace build and rebuild shared deps | `Cargo.toml` |
| PR CI wall time | About 4 min, set by `test` (median 228 s; its nextest step 190 to 364 s). clippy 48 s (140 s cold), doc 50 s, test-macos 40 s, the rest under 20 s | 7 `ci.yml` runs, GitHub REST |
| Release | apple-darwin leg 788 s (both arches built one after the other on one runner); x86_64-musl 323 s; aarch64-musl 237 s; npm 310 s | release run 47043853244 |
| Cloud session start | `target/` starts empty, so every session builds from cold. On 2026-12-03 the warm-up failed: the 1.100.0 toolchain had no working cargo | `target/warmup.log` |
| Duplicated CI work | clippy, test and doc keep separate caches; a push to `main` re-runs CI on code the PR already passed; tui-parity and the evals each build the binary with their own cache | `ci.yml`, `tui-parity.yml` |

**Build speed: the plan (designed and mostly built 2026-12-03)**

Three numbers define build speed. Record each before and after every step (Principle: measure before tuning).

| Number | Today | Target |
|---|---|---|
| A. Cloud session start to first `nextest -p` run | 201 s cold warm-up to all test binaries built (2026-12-03, after the toolchain fix) | under 60 s. With `dev-cache` only hoocode crates compile: the proof compiled 78 hoocode units and no third-party unit. EN-31 (2026-12-03, step 0 in this container): `dev_cache.sh fetch` streams download and extraction, 31 s for the 1.1 GB gzip at the measured 34 MB/s (mtime step 0.1 s), then the first `nextest run -p hoocode-ai-types` 5 s: about 36 s plus the hook's toolchain and nextest checks. The warm-up's workspace `nextest --no-run` then compiles 0 units (1 s) |
| B. PR CI wall time | about 4 min | under 2 min 30 s; docs-only PRs under 30 s |
| C. Edit a mid-graph crate, then `nextest run -p <crate>` | 37 s after touching `hoocode-agent-types` (`-p hoocode-code-subagents --no-run`). A `-p` build after a workspace build recompiled 35 third-party crates (tokio, reqwest, rmcp, ratatui and others), 33 s. After EN-20: 14 | fewer crates rebuilt and linked; set the number after EN-5 |

"Move the crates online, then download them" means compiled output is built once, stored online and downloaded. Source is not enough: a crate registry hands out source, and cargo still compiles it. Two stores, both free, neither needs a secret:

| Store | Holds | Read by | Item |
|---|---|---|---|
| A rolling GitHub prerelease `dev-cache` on this public repo | Every compiled unit of a workspace test and clippy build, hoocode units and test binaries included (EN-31), for Linux x86_64 and, when the repository variables `DEV_CACHE_MAC_CARGO_HOME`, `DEV_CACHE_LINUX_CARGO_HOME` or `DEV_CACHE_LINUX_ARM_CARGO_HOME` are set, for the user's Mac (aarch64), Linux laptop (x86_64) or Linux ARM box (aarch64). Keyed by host, `rustc -V`, `CARGO_HOME` and the third-party part of `Cargo.lock`, with the commit it was built from | Cloud sessions and the user's Mac, Linux laptop and Linux ARM box, at session start when `target/` holds no units | EN-16, EN-31 |
| The GitHub Actions cache through sccache (`SCCACHE_GHA_ENABLED`) | Every compiled unit, third-party and hoocode, per rustc invocation | Every CI job and branch | EN-17 |

Phases, in order. Each phase ends green and is measured.

| Phase | Items | Moves |
|---|---|---|
| P0 Fix and measure | EN-29, EN-28, EN-16 step 0 | A working toolchain at session start; baselines for A, B and C; proof that cargo reuses downloaded units |
| P1 Download, do not compile | EN-16, EN-17 | A and B |
| P2 Cut heavy units | EN-18, EN-19, EN-20 | A, B and C: aws-lc off the critical path, one HTTP stack, no feature-set rebuilds |
| P3 Reshape the graph | EN-21, EN-22, EN-23 | C: fewer rebuilds and links after an edit |
| P4 Reshape CI | EN-24, EN-25, EN-26, EN-27 | B and release time |
| P5 Re-measure | EN-5, EN-30 | Decide mold and test-binary changes on the new numbers |

**Session hooks (`.claude/settings.json`, SessionStart)**

One hook command runs four scripts in order (hooks in one group run in parallel, so they are chained). Timeout 1200 s.

1. `scripts/dev/ensure_toolchain.sh` reinstalls the pinned toolchain when `cargo -V` fails (each rustup call under `timeout`). It exits 0 on failure.
2. `scripts/dev/ensure_nextest.sh` installs cargo-nextest if it is missing (binstall, then the prebuilt tarball, then `cargo install --locked`). It exits 0 on failure.
3. `scripts/dev/prune_target.sh --apply --if-over 15 --quiet`. When `target/` is over 15 GB, it deletes units older than 3 days and stale units under the pre-rename names. It reads cargo 1.100's build-dir layout (`debug/build/<package>/<hash>/{fingerprint,out}`, one unit per hash dir) and the old one (`deps`, `.fingerprint`, `build/<name>-<hash>`). An oversized incremental cache keeps only the newest session. Fetched dev-cache units carry CI mtimes; they count as built at the fetch time (the mtime of `target/dev-cache.commit`), so a prune removes them only once the fetch is over 3 days old.
4. `scripts/dev/warm_up.sh` returns at once and, in the background, first runs `scripts/dev/dev_cache.sh fetch` (EN-16, EN-31: when `target/debug` holds no units, download the `dev-cache` asset for this host, rustc, `CARGO_HOME` and the third-party part of `Cargo.lock` and extract it in the same stream; zstd if installed and published, else gzip; `HOOCODE_DEVCACHE=0` opts out. Then the mtime step: unchanged tracked files get 2000-01-01, changed files get now, so cargo rebuilds only the crates changed since `dev-cache.commit` and their dependents. One line: `dev_cache: hit <key>, <n> files changed since <sha7> (<asset>, <size>, <secs>s)`. Fetch holds cargo's build and artifact locks, with `flock`, or with python3 on macOS where there is none, so a cargo command started meanwhile waits; if a build already holds them for 30 s, fetch is a miss. Directories come from `cargo metadata` (`build_directory`, `target_directory`), so a target-dir or build-dir in a cargo config is honoured. Fetch is skipped when the build dir holds units outside `debug/` (release, another target), since the mtime step could make those look fresh. The script runs on macOS (bash 3.2, BSD tools) as well as Linux), then a `nextest --no-run` build (not on macOS, the 8 GB machine: fetch only, no stamp). It is skipped when a stamp (`Cargo.lock` plus `rustc -V`) younger than 3 days matches, when free disk is under 8 GB, or with `HOOCODE_WARMUP=0`. While it runs it holds cargo's build lock, so cargo commands wait.

The Stop hook (clippy per touched crate) and the PostToolUse hook (rustfmt) are not wired (EN-1).

**CI (`.github/workflows/ci.yml`)**

Runs on pull requests to `main`, nightly at 04:17 UTC, by hand, and when `release.yml` calls it (gates, off by default). Superseded PR runs are cancelled. Every cargo command uses `--locked`. `CARGO_INCREMENTAL=0`. The toolchain comes from `rust-toolchain.toml`.

| Job | Runs | On PRs |
|---|---|---|
| fmt | `cargo fmt --all -- --check` | yes |
| clippy | `cargo clippy --workspace --all-targets -- -D warnings` | yes |
| test | `cargo nextest run -P ci --locked --workspace --no-fail-fast` | yes |
| test-macos | the platform-sensitive packages on `macos-latest` | only with the label `ci:macos` (nightly, release gates and by hand: always) |
| doc | `cargo doc --locked --workspace --no-deps` | yes |
| test-layout | fails on any test file outside `tests/it/` | yes |
| guards | `scripts/ci/no_cortex.sh`; `scripts/ci/no_literal_keys.py` (key names in UI text come from the keymap); `scripts/maps/packages.py --check` (crate map) | yes |
| firewall | `scripts/ci/check_dep_firewall.py`; `install/install.sh` and the npm launcher parse under sh and dash; launcher tests run under sh and dash | yes |
| subagent-evals, subagent-evals-nightly | fast eval suite; nightly fault matrix and 10-minute soak | no: schedule or by hand |

Other workflows: `fuzz.yml` (nightly 03:37 UTC, 9 fuzz targets); `tui-parity.yml` (goldens, see above); `models-sync.yml` (Mondays 06:00 UTC, opens a PR that refreshes `models.json`; the bot merges nothing); `dev-cache.yml` (EN-16, EN-31); `ci-macos-label.yml` (adding `ci:macos` re-runs the PR's latest CI run with macOS); `retry-no-runner.yml` (see below).

**Workflows and labels** (2026-12-04). Labels are `group:value`, no spaces.

| Workflow | Starts on | Labels it reads | Publishes |
|---|---|---|---|
| `ci.yml` | PR, nightly, by hand, release gates | `ci:macos` (PR only, read live) | nothing; `ci-ok` is the required check |
| `ci-macos-label.yml` | the label `ci:macos` added to a PR (`pull_request_target`, so fork PRs work) | `ci:macos` | nothing; re-runs the PR's latest CI run unless macOS already ran |
| `merge-release.yml` | push to `main` (skips `Release vX` commits) | `release:patch`, `release:minor`, `release:major`, `release:gates` (old `rust:*` and `release:run-gates` still accepted) | calls `release.yml` |
| `release.yml` | `merge-release.yml`, or by hand (level, gates) | none | version commit and tag on `main`, GitHub release, then `binaries.yml` |
| `binaries.yml` | `release.yml`, a GitHub release made by hand, or by hand | none | 4 archives (one macOS job builds both darwin targets), `SHA256SUMS`, npm, PyPI |
| `retry-no-runner.yml` | CI, Release, Merge Release or dev-cache finishing as failed | none | nothing; re-runs failed jobs when a job got no runner and no job ran and failed, at most twice per run |
| `dev-cache.yml` | nightly, by hand, `main` pushes that change `Cargo.lock` or the toolchain | none | the `dev-cache` prerelease |
| `live-tools.yml` | the label `ci:live-tools` added to a PR, or by hand | `ci:live-tools` | nothing; builds the release binary, installs it with `install.sh`, then runs the built-in tools on real pages and a real Chrome, and on Muse Ember 1.1 when the secret `OPENCODE_API_KEY` is set (media providers are a local stand-in) |
| `fuzz.yml`, `tui-parity.yml`, `models-sync.yml` | schedule or by hand | none | `models-sync` opens a PR |

Other labels: `deps:cargo`, `deps:actions` (Dependabot); `area:cli`, `area:tui`, `area:docs`; GitHub's defaults (`bug`, `enhancement` and so on).

**Release**

Two ways to release, both through `release.yml`:

1. A merged PR with label `release:patch`, `release:minor` or `release:major`. `merge-release.yml` (on push to main) calls `release.yml`: gates only with `release:gates`, then bump, move `[Unreleased]` into the new version's changelog section (`scripts/bump_changelog.py <version> <date>`, picked up by the release commit), `cargo update --workspace`, tag, GitHub release. Then `binaries.yml` builds, then `SHA256SUMS`, npm and PyPI.
2. `release.yml` run by hand (`workflow_dispatch`: level, and `gates`, off by default).

Gates are off by default: the ruleset makes a PR be up to date with `main` and pass `ci-ok` before it merges, so `main` is the tree CI passed. When on, they include macOS. A job that gets no runner is retried by `retry-no-runner.yml`, at most twice.

Binaries are built only for releases (a labelled merge, `release.yml` by hand, or a GitHub release made by hand). There are no nightly or per-merge builds. Each archive is `hoocode-<target>.tar.gz` and holds `hoocode`; `hoo` is a link.

| Target | Note |
|---|---|
| `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | Static. One binary runs on every distro |
| `apple-darwin` (aarch64 and x86_64) | Both arches built in one job on one arm64 runner (one macOS runner per release, 2026-12-04) |

| Channel | What | Checks |
|---|---|---|
| Archives | Four targets from `binaries.yml`, plus `SHA256SUMS` | sha256 list |
| curl installer | `install/install.sh`, served from the site and synced from this repo. Installs to `~/.hoocode/bin` | Verifies `SHA256SUMS`; test-runs the new binary before it replaces anything |
| npm | `hoocode` (primary); `@kolisachint/hoocode` (alias, same version); `@kolisachint/hoocode-{darwin,linux}-{arm64,x64}` | POSIX sh launcher `exec`s the platform binary, so no Node process stays up. No postinstall. Platform packages gated by `os` and `cpu`. Published with provenance |
| PyPI | `hoocode`: a thin downloader that fetches the matching archive on first run | Checks sha256 against `SHA256SUMS`; caches the binary |

The npm and PyPI publish scripts check the registry after upload and fail the job if the version is not visible yet (propagation can take about 11 minutes). Re-runs skip versions that already exist. Verify a release with `python3 scripts/npm/publish_packages.py <dist-dir> --verify-only`.

Not shipped: Windows (no build; the npm main package is `os`-gated), crates.io (dropped), signed macOS builds (ad-hoc signature only). Yarn Berry 2+ is unsupported: it runs bins with `node`.

### Decisions

| Date | Decision |
|---|---|
| 2026-09-24 | Volatility isolation: volatile crates sit behind hoocode-owned adapter crates, enforced by the dependency firewall |
| 2026-09-29 | Errors are hand-written enums. No `anyhow`, no `thiserror` |
| 2026-09-29 | No new crates for build speed. More crates mean more test binaries |
| 2026-10-01 | Binaries are built only for labelled releases or hand-pushed tags. No nightly or per-merge builds |
| 2026-10-01 | A release runs the CI gates first, then tags, then builds binaries |
| 2026-10-02 | One integration-test binary per crate, under `tests/it/`. The `test-layout` job enforces it |
| 2026-10-08 | Scope rule: keep what standards cover and what is used; drop vendor-only extras and code nothing calls |
| 2026-10-08 | crates.io publishing dropped. Users get archives, npm, PyPI and the curl installer |
| 2026-11-17 | wasmtime 48 LTS is allowed in one owner crate (dep-firewall owner), always on, no feature flag. The toolchain pin moves to current stable and `rust-version` to at least 1.95 with PL-7. Measured cost: plugins.md |
| 2026-10-10 | `[profile.dev] debug = false`. Panic file and line still come from `Location::caller` |
| 2026-10-10 | Prune `target/` at session start. Never `cargo clean` unless asked |
| 2026-10-14 | Rename to hoocode is done: `HOOCODE_` env only, no aliases, `~/.hoocode` data, no pre-rename names |
| 2026-10-14 | The pre-rename data folders were merged once into `~/.hoocode`, by copy. Nothing reads them now. hoocode never deletes them |
| 2026-10-14 | `hoocode-agent-mcp` is kept as the home of the MCP client |
| 2026-10-14 | `.agents` is read for skills, commands, agents, AGENTS.md and MCP config. hoocode writes only the scheduled-task store there |
| 2026-10-14 | Flaky tests are fixed, never quarantined |
| 2026-10-14 | The macOS test job runs on pull requests and blocks them |
| 2026-10-15 | SessionStart runs the nextest install, the prune and the warm-up. `HOOCODE_WARMUP=0` opts out |
| 2026-10-19 | CI wiring applied: the `guards` job, the goldens workflow and the macOS PR job |
| 2026-10-29 | Release profile: thin LTO, one codegen unit, stripped symbols, unwind kept (built 2026-10-30) |
| 2026-11-04 | Plain words only in TUI text. `scripts/ci/plain_words.sh` runs in the CI `guards` job (EN-8, since 2026-11-11) |
| 2026-12-03 | Build speed is three measured numbers: A cloud session start to first test, B PR CI wall time, C edit to `nextest -p`. Every build-speed change records them before and after |
| 2026-12-03 | "Crates online" means compiled output, not source. hoocode crates are not published to crates.io or a private registry for speed: cargo compiles downloaded source again, and hoocode crates are only 112 s of 553 s unit time. Compiled units are stored online and downloaded instead: the `dev-cache` prerelease for cloud sessions (EN-16) and sccache on the GitHub Actions cache in CI (EN-17) |
| 2026-12-03 | sccache is allowed in CI with the GitHub Actions cache backend. It needs no bucket and no secret, so the old reason for not using it does not hold in CI. A remote sccache bucket for dev machines is still not done |
| 2026-12-03 | One TLS crypto provider: ring. aws-lc-rs and aws-lc-sys are banned once EN-18 lands; the dependency firewall lists them |
| 2026-12-03 | Restructure by moving dependency edges, not by adding crates (the 2026-09-29 rule holds). Merging a tiny crate into its only dependent is allowed |
| 2026-12-03 | wasmtime stays always on (2026-11-17). Its compile cost is paid by the caches (EN-16, EN-17), not by a feature flag |
| 2026-12-03 | `main` is covered by PR CI plus the nightly run; CI no longer runs on push to `main`. The one required check is `ci-ok`, which passes when every gate passed or was skipped (user, EN-26) |
| 2026-12-04 | macOS runners are often not available: 13 of 65 macOS jobs in the week to 2026-12-03 got no runner and were cancelled after 15 minutes, stalling merges and two releases. So: macOS tests run on a PR only with the label `ci:macos` (read live; adding it re-runs CI), and always nightly, in release gates and by hand; a release builds both darwin targets in one job; `retry-no-runner.yml` re-runs failed jobs when a job never got a runner (no steps, no runner, waited 10 minutes or more), at most twice, never for a job that ran and failed. No repository-wide macOS switch: the choice is per PR (user) |
| 2026-12-04 | One label scheme, `group:value` without spaces: `release:patch`, `release:minor`, `release:major` (were `rust:*`), `release:gates` (was `release:run-gates`), `ci:macos`, `deps:cargo` and `deps:actions` (Dependabot, were `rust`, `dependencies`, `github_actions`), `area:cli`, `area:tui`, `area:docs`. `merge-release.yml` still accepts the old release labels. Removed: `release:skip-gates` (read by nothing), `release:crates` and the `publish_crates` input (did nothing; closes EN-10), `release-tag.yml` (one release path), the two name-reservation workflows (done). Release gates are off by default in both paths, on with `release:gates` or the `gates` input (user) |
| 2026-12-04 | `dev-cache` also serves the user's Linux laptop (user; Omarchy, x86_64). It shares the cloud's host triple but not its `CARGO_HOME`, so the cloud cache misses there. `pack-linux-laptop` in `dev-cache.yml` builds on `ubuntu-latest` with `CARGO_HOME` set to the repository variable `DEV_CACHE_LINUX_CARGO_HOME`; unset, the job is skipped. Publishing now prunes and writes release notes per slot (host plus `CARGO_HOME` hash), so the two Linux caches do not prune each other. Built on Ubuntu, the build scripts run on a newer glibc (Arch). On the laptop, run `scripts/dev/dev_cache.sh fetch` in a fresh clone or with an empty `target/` |
| 2026-12-03 | `dev-cache.yml` sets `CARGO_INCREMENTAL=1`. The first CI-built cache hit in a cloud session but rebuilt all 75 hoocode units: GitHub runner images set `CARGO_INCREMENTAL=0`, sessions use cargo's default (on), and incremental is part of the profile hash of workspace units only (third-party units are never incremental, so they matched). With incremental off in the session the same cache rebuilt 0 units. Step 0 had packed in a session, so it could not see this. Any setting that feeds the profile hash (`CARGO_PROFILE_*`, `RUSTFLAGS`) must match between the builder and the sessions |
| 2026-12-03 | `main`'s ruleset (PR, `ci-ok`, linear history) refused `release.yml`'s direct push of the "Release vX" commit (GH013), and the non-atomic push still created the tag `v1.0.2` on a commit outside `main`. On a personal repo the bypass list offers no GitHub Actions entry, only roles, Dependabot and the coding agent, and `GITHUB_TOKEN` has no role. So `release.yml` pushes with the secret `GH_TOKEN` (the owner's token, already used by `models-sync.yml`; needs Contents: write on this repo; the owner is a repository admin, which the ruleset bypasses) and falls back to `GITHUB_TOKEN`; the push is `--atomic`. Pushes with that token start workflows: `release-tag.yml` already refuses the bot's release commit (user) |
| 2026-12-03 | `ci-ok` passes only when each gate's result is `success` or `skipped`. Before, it failed only on `failure` or `cancelled`, so a `test-macos` job that never got a runner (result `abandoned`, #215) let `ci-ok` pass with no macOS run. Cost: no free macOS runner blocks merges until the job is re-run (user) |
| 2026-12-03 | reqwest stays on 0.12 for hoocode's own clients until the default trust set is decided. OS roots stay opt-in (`--use-system-ca`) |
| 2026-12-03 | `dev-cache` also holds hoocode's own units and test binaries (EN-31). Freshness is content-aware: after a fresh unpack, every tracked file not changed since the cache commit (`git diff` plus `git status`) gets the mtime 2000-01-01 and every changed file gets now. Never commit dates or git-restore-mtime: a branch older than the cache would then reuse main's compiled code, a wrong build. Changed files get max(now, pack time + 2 s), against clock skew, and are stamped first; the status is read again afterwards to catch edits made meanwhile. If the cache commit cannot be fetched or any step fails, every tracked and untracked file gets that new time, so every hoocode crate rebuilds (never a stale unit). Not covered: local edits to files marked `--skip-worktree` or `--assume-unchanged`, which `git status` does not show. `pack` refuses a checkout whose tracked files differ from HEAD |
| 2026-12-03 | The 21 low-churn crates are not released as versioned crates to skip their compile: they are 9.4 s of unit time (about 3 s wall), and `hoocode-ai-types` alone has 35 dependents, so every change to one would need a release and version bumps. EN-31 reuses their compiled units instead |
| 2026-12-03 | `prune_target.sh` keeps fetched dev-cache units for 3 days after the fetch, not after the CI build: units count as built at the mtime of `target/dev-cache.commit`. It does not skip a target outright: units the session rebuilt since still age normally |
| 2026-12-03 | `dev-cache` also serves the user's Mac (user). Measured in a cloud container with the Linux cache: a checkout at another path, or another `RUSTUP_HOME`, rebuilt 0 units; another `CARGO_HOME` rebuilt every unit, because cargo's fingerprints hold the absolute path of registry sources. So the key is `dev-cache-<host>-<rustc>-<CARGO_HOME sha256, 8 hex>-<Cargo.lock third-party sha256, 16 hex>`, and a mismatch is a quick miss, not a 1 GB download of units that rebuild anyway. `pack-macos` in `dev-cache.yml` builds on `macos-latest` with `CARGO_HOME` set to the repository variable `DEV_CACHE_MAC_CARGO_HOME` (the Mac's own, e.g. `/Users/<name>/.cargo`); unset, the job is skipped. Each host publishes and prunes only its own assets and its own line of the release notes. A Mac fetches only when its `target/` holds no units (a fresh clone, or after the target was emptied): it does not speed up incremental builds in a warm target. The mtime step sets unchanged tracked files to 2000-01-01 there too |
| 2026-12-03 | Cargo 1.100 (the pinned toolchain) uses the build-dir layout `target/debug/build/<package>/<hash>/{fingerprint,out}`; test binaries live in `out/`. There is no `deps/` or `.fingerprint/`. Scripts that read `target/` handle both layouts (`dev_cache.sh`, `prune_target.sh`) |
| 2026-12-21 | `release.yml` moves `[Unreleased]` into a new `## [x.y.z]` changelog section at bump time (`scripts/bump_changelog.py`, `--self-test` in the CI `guards` job). The in-app changelog keeps only versioned sections, so entries left under `[Unreleased]` (1.0.9 to 1.0.21) were invisible in the startup notice and `/changelog`; those entries were restructured into their own sections, each under the first release tag containing the change, and `/changelog` now lists newest first. The script is a no-op with no entries and fails if the version section already exists |
| 2026-12-25 | Speedup fixes. `ci.yml`: clippy, test, test-macos and doc use `SCCACHE_GHA_RW_MODE=READ_ONLY` on pull requests (the cache was 10.85 GB over a 10 GB limit), so only nightly, manual and release-gate runs write it; sccache errors are logged and printed (`scripts/ci/sccache_errors.sh`). `ci-ok` passes the nightly when only `test-macos` is `abandoned` and the API shows no runner and no steps; pull requests and release gates stay strict. `dev_cache.sh publish` uploads to `tmp-` names with a time limit and retries, then replaces the old assets, `.sha256` last (a hung upload had left the cloud slot without its `.tar.gz`). `warm_up.sh` no longer needs `setsid` (absent on macOS, so it did nothing there) and on macOS only fetches the dev cache |

### Open

| ID | Item | Size | Trigger or gate | Design notes |
|---|---|---|---|---|
| EN-1 | Wire the Stop hook and the PostToolUse hook | S | None | Stop: map `git diff --name-only HEAD` plus untracked files to `crates/<name>/`, run `cargo clippy -p <each> --all-targets -- -D warnings`, exit 2 on failure with the short errors; skip when no `.rs` changed; bound the timeout. PostToolUse: `rustfmt --edition 2021 <file>` on the edited `*.rs` only, no `cargo check` |
| EN-2 | `[workspace.lints]` | S | None | `rust.unused_must_use = "deny"`; `clippy.all = { level = "warn", priority = -1 }`; `[lints] workspace = true` in all 76 crates. No pedantic groups. CI keeps `-D warnings` |
| EN-3 | Hygiene job: `cargo machete` and `cargo deny check` | S | None | Add `deny.toml`. Neither exists today |
| EN-4 | Highlight opt-level experiment | S | Measure with EN-5 | `[profile.dev.package.hoocode-tui-highlight] opt-level = 1`. `highlight_gold` took 10.8 s in debug. Keep only if the test gain beats the slower rebuild of that crate. No blanket `"*"` override |
| EN-5 | Re-measure the build and decide on mold | M | After EN-2 and EN-4 | Measure a clean `cargo check --workspace --all-targets --timings`, a clean `cargo nextest run --workspace --no-run`, and a base-crate edit followed by both. Adopt mold only if linking is over 30% of an incremental `nextest --no-run`. Linux only, never macOS |
| EN-6 | Doctests: CI runs none | S | User picks: recommend adding a doctest step for the crates that have doctests | The earlier CI plan put `cargo test --doc` in CI; `ci.yml` `test` runs nextest only. Either add the step or drop the rule and keep `doctest = false` |
| EN-7 | MSRV job | S | None | Build with the `rust-version` MSRV (1.95 since PL-7), `--locked`, the way the other jobs run. Nothing checks `rust-version` today |
| EN-9 | Self-update prints the right command for the install method | S | User asks for `hoocode update` to be fixed | Under `~/.hoocode/bin`: the curl command. Under `node_modules`: the npm command. PyPI runs from the user cache dir: the pip command. Today `hoocode-code-update` does not detect the method |
| EN-10 | Done 2026-12-04: the `publish_crates` input, the `crates` job and the `release:crates` label are gone (see Decisions) | S | Next edit to `release.yml` | The input does nothing; the job prints a notice. Or re-enable it with a paced publish script |
| EN-11 | Windows build | M | User asks for Windows | Add `x86_64-pc-windows-msvc` to `binaries.yml`, a `.zip`, an `install.ps1` and a `win32-x64` npm package. The old Windows leg was the slowest part of a release |
| EN-12 | macOS signing | M | Users hit the browser warning, and the user has an Apple Developer ID | `codesign` and `notarytool` in `binaries.yml`. Only browser downloads are quarantined; curl, npm and `gh` downloads run without it |
| EN-13 | Subagent fast evals on PRs | S | User decides | Today they run nightly and by hand only. Run them on PRs that touch `hoocode-code-subagents` |
| EN-14 | Point code comments and config at the seven design docs | S | None | 93 files under `crates/`, `scripts/` and `clippy.toml` still name removed docs (`concurrency.md`, `reliability.md`, `plugins.md`, `mcp.md`, `tui-*`, `themes-keybindings*`, `decisions-*`, `archive/`, `migration/tui-parity`). Find them with `grep -rnE "docs/design/[a-z0-9-]+\.md\|archive/\|migration/tui-parity" crates scripts clippy.toml`. Map: concurrency, reliability, performance, perf-short-sessions to `runtime.md`; mcp, web-tools, semantic-search, scheduler-and-loop, extras, scoped-models, rpc-approvals, app-server to `agent.md`; plugins, extension-runtime to `plugins.md`; subagent-* to `subagents.md`; tui-*, mission-control, themes-keybindings*, footer, radar to `tui.md`; build-speed, distribution, naming-and-paths to `README.md`. Comment text only, no behaviour change. Also fix the reversed comment at `code-tui-widgets/tests/it/tool_rows.rs:3` and the dead `TOOL_NAMES` comment at `code-tui-selectors/src/settings_selector.rs:650` |
| EN-15 | Drop dead `archive/` entries from `scripts/ci/no_cortex.sh` | S | None | Remove the four `:(exclude)archive/...` allowlist lines and the stale "staged (not yet applied)" header line. The guard passes without them |
| EN-16 | Built 2026-12-03 (`scripts/dev/dev_cache.sh`, `dev-cache.yml`, called from `warm_up.sh`). Assets come in zstd and gzip, since the cloud image has no zstd. First real hit needs the workflow to run on `main`. Prebuilt dependency cache for cloud sessions (`dev-cache`) | M | Step 0 first: prove cargo reuses the units | A new workflow `dev-cache.yml` runs nightly and on every `Cargo.lock` or `rust-toolchain.toml` change on `main`. It runs on `ubuntu-latest` with the session's exact paths and settings: checkout at `/home/user/hoocode`, `CARGO_HOME=/root/.cargo`, the pinned toolchain, the dev profile, the same `CARGO_INCREMENTAL` as sessions. It runs `cargo nextest run --workspace --no-run` and `cargo clippy --workspace --all-targets`, then drops every hoocode unit (they change daily) and packs `target/debug/{deps,build,.fingerprint}` with zstd as `dev-cache-<rustc version>-<Cargo.lock sha256 first 16>.tar.zst`, plus a `.sha256`. It uploads to a rolling prerelease `dev-cache` and keeps the newest 3 assets. Size budget 1.5 GB compressed (the GitHub limit is 2 GB per asset). Session start: `scripts/dev/warm_up.sh` computes the key, downloads the matching asset without a token (the repo is public), checks the sha256, extracts it into an empty `target/`, then starts the existing warm-up, which now compiles only hoocode crates. Any miss, size or checksum failure falls back to today's cold path and logs one line. Step 0: build, pack, extract in a fresh container, then `cargo build`; it must report only hoocode crates compiling. If cargo rebuilds the third-party units (fingerprints hold absolute paths or mtimes), stop and record why. Needs EN-29 first. The environment may need the GitHub release-asset download host allowed; check with `get_environment` when it is built. macOS (local dev) is out of scope: its paths differ and it keeps a warm `target/` |
| EN-17 | Built 2026-12-03. Keep-or-revert check after 10 PR runs. sccache on the GitHub Actions cache in CI | S | None | `mozilla-actions/sccache-action`, `SCCACHE_GHA_ENABLED=true`, `RUSTC_WRAPPER=sccache` in clippy, test, test-macos, doc, the evals, tui-parity, fuzz and binaries. `CARGO_INCREMENTAL=0` already holds, which sccache needs. Keep `Swatinem/rust-cache` for `~/.cargo` only (`cache-targets: false`). Gain: a PR that touches 3 crates gets cache hits for the other 75, which rust-cache cannot give (it caches only third-party units, and only per job key). Watch the 10 GB per-repo cache limit; one key prefix per OS. Keep it only if the `test` job median drops by at least 25% over 10 runs and the hit rate (`sccache --show-stats`, printed at job end) is over 80%  Measured 2026-12-25 over 10 PR runs: hit rate mostly 21-55%, two runs 75-98%; `test` job median about 282 s; repo cache 10.85 GB of 10 GB. Neither bar is met; PR runs now only read the cache (see Decisions), re-measure before keeping or reverting |
| EN-18 | Blocked 2026-12-03: rmcp 3.11.0 depends on reqwest 0.13 with default features, and its default TLS is rustls with aws-lc-rs. Trigger: rmcp lets dependents turn reqwest defaults off (upstream issue to open). Drop aws-lc: ring as the one crypto provider | M | None | Today aws-lc-sys comes in through rustls (the reqwest 0.13 default, from rmcp) and jsonwebtoken (hoocode-ai-provider-google). Set ring everywhere: rustls `default-features = false` with `ring`; reqwest without its aws-lc default; jsonwebtoken `rust_crypto`; tokio-tungstenite and rustls-platform-verifier with ring. Read the feature names from the exact locked versions (rmcp 3.11.0, reqwest 0.12.28 and 0.13.5, jsonwebtoken 11.1.0), not from memory. If rmcp forces aws-lc, open an upstream issue and keep rmcp's reqwest on the smallest feature set until it is fixed. Done when `cargo tree -i aws-lc-sys` is empty and the firewall bans it. Gain: the 51 s build script and the C and cmake toolchain leave the critical path; the musl cross builds also get simpler |
| EN-19 | Not taken 2026-12-03: reqwest 0.13 `rustls` trusts the OS store by default (rustls-platform-verifier). That would bypass the opt-in `--use-system-ca` and could fail on systems without CA files (static musl binary). Trigger: a decision on the default trust set. One HTTP stack: reqwest 0.13 only | S | After EN-18 | Move the 12 direct reqwest 0.12 users to 0.13, the version rmcp uses. The HTTP adapter crate in `scripts/ci/dep-firewall.json` is the only place that changes behaviour. Then work down `cargo tree --duplicates`: bump hoocode's own direct deps where upstream allows (rand, base64, sha2, getrandom). Do not fork or patch upstream crates for this |
| EN-20 | Built 2026-12-03: 61 third-party deps in `[workspace.dependencies]`, feature graph unchanged. `[resolver] feature-unification` is unstable in cargo 1.100 (ignored without `-Z`); third-party rebuilds on a `-p` build dropped from 35 to 14. Trigger for the rest: cargo stabilises feature unification. One feature set: workspace dependencies and workspace feature unification | S | None | Move every third-party dependency to `[workspace.dependencies]` with its features stated once; crates use `dep.workspace = true`. Turn on cargo's workspace feature unification (`[resolver] feature-unification = "workspace"` in a new `.cargo/config.toml`) if cargo 1.100 has it stable; check the cargo book for that version first. If it is not stable, the workspace table alone narrows the drift. Gain: `cargo check -p`, `clippy -p` and `nextest run -p`, the agent loop's commands, reuse the units a workspace build made instead of rebuilding tokio, serde and friends with another feature set. This replaces cargo-hakari, which stays on Not doing |
| EN-21 | Partly built 2026-12-03: `hoocode-agent-compaction` takes a `SimpleStreamFn` from the caller; the registry is a dev-dependency there. `hoocode-code-agent-session` still uses the registry (`services.rs` default stream fn, `auto_name.rs`, `session.rs` cleanup), so the longest chain is still 14. Next: inject those three from `hoocode-code-cli`. Lift the provider registry out of the agent layer | M | After EN-28 (baseline C) | `hoocode-agent-compaction` uses `hoocode-ai-registry` only for `complete_simple`, at two call sites (`src` lines 313 and 542). Take the completion function from the caller instead (a `complete` argument or a trait object built on `hoocode-ai-stream` types). Check every other path into the registry with `cargo tree -i hoocode-ai-registry -e normal`. After the move, the registry, the 7 provider crates and the OAuth crates sit beside the agent stack and meet it only in `hoocode-code-cli`. The longest chain drops from 14 to about 10 crates, providers compile in parallel with the agent layer, and a provider edit no longer rebuilds agent-session, permissions, subagents, the tui crates and their test binaries |
| EN-22 | Needs a design (2026-12-03): tui-widgets also uses `live::tail` and `live::is_running` (the RunTail engine with its statics) and `SubagentInbox` records, which depend on `SubagentPool` and `TaskResult`. Choose: tui-app passes a snapshot into the widgets, or move the engine and inbox read model down. Take the TUI off the subagent engine | M | After EN-21 | `hoocode-code-tui-widgets` uses only `live::{settled_steps, run_for_tool_call, SettledStep}` and `inbox::subagent_inbox` from `hoocode-code-subagents`. Move these read-only views (data types and pure functions over the ledger) into the existing lower crate that owns the ledger records, or have `hoocode-code-tui-app` pass them in. No new crate. Then a change to subagents (393 touches in 90 days) no longer rebuilds tui-widgets, tui-selectors and their test binaries, and the subagent engine builds in parallel with the TUI. Done by a Haiku subagent (TUI rule) |
| EN-23 | Built 2026-12-03: `hoocode_tui_components::editing`, `hoocode_code_cli::print`, `hoocode_ai_models::catalog`. 78 to 75 crates. Merge tiny crates into their one dependent | S | None | `hoocode-tui-editing` (303 lines, 1 dependent) into `hoocode-tui-components`; `hoocode-code-print` (297, 1) into `hoocode-code-cli`; `hoocode-ai-models-catalog` (24 lines, data only) into `hoocode-ai-models`. 78 to 75 crates, up to 6 fewer test binaries to link. Keep the public paths with a `pub mod` in the target crate. Same commit: `docs/maps/packages.md`, the firewall list, `[package.metadata.hoocode] publish`. Not merged: `hoocode-home` (11 dependents), `hoocode-tui-glyphs` (3, none main), `hoocode-ai-sse` (2) |
| EN-24 | Built 2026-12-03 with `ci-ok`. Skip Rust jobs on docs-only changes | S | None | A first `changes` job diffs against the base. When only `docs/**`, `*.md` outside `crates/`, or `.github/ISSUE_TEMPLATE/**` changed, clippy, test, test-macos and doc are skipped. A final `ci-ok` job needs every job and passes when they passed or were skipped; branch protection requires only `ci-ok`. fmt, guards and test-layout still run (seconds). Design sessions are docs-only, so their PRs finish in under 30 s |
| EN-25 | Build tests once, run them in parallel | S | After EN-17, only if `test` is still over 150 s | Step 0: split the `test` job time into compile and run (`nextest run --no-run`, then the run). If run time is over 90 s: one `build-tests` job runs `cargo nextest archive --workspace --archive-file nextest.tar.zst` and uploads it; two `test` jobs download it and run `--partition hash:1/2` and `hash:2/2` with no compile. If compile dominates, stop: EN-17 and P3 are the fix |
| EN-26 | Built 2026-12-03: `push: main` removed. The user turns on branch protection for `main` requiring `ci-ok`. CI on `main` only when the PR result does not cover it | S | User decides (recommend yes) | Today every push to `main` re-runs all of CI on code the PR just passed. Proposed: require pull request branches to be up to date before merging, drop the `push: main` trigger, and keep the nightly run (04:17 UTC) on `main`. `release.yml` still calls CI as its gate when asked. Risk: two PRs merged the same day are tested together only by the nightly run; the up-to-date rule makes that rare |
| EN-27 | Built 2026-12-03. The per-target non-release artifact is now named `hoocode-<triple>`. Release: one macOS leg per arch (replaced 2026-12-04 by one macOS job for both arches; its artifact is `hoocode-apple-darwin`) | S | Next edit to `binaries.yml` | The apple-darwin leg builds both arches one after the other on one runner (788 s, the longest release job). Split it into two matrix legs that run in parallel, `aarch64-apple-darwin` and `x86_64-apple-darwin`, both on `macos-latest` (arm64; x86_64 as a cross target). The lipo or packaging step, if any, moves to the checksums job. With EN-17, the release legs also reuse compiled units across releases |
| EN-28 | Done 2026-12-03: numbers A, B and C in the plan table. Baselines for numbers A, B and C | S | None (first step of P0) | A: a fresh cloud session, time from start to the first `cargo nextest run -p hoocode-ai-types` passing. B: median wall time of the last 10 PR runs of `ci.yml`. C: touch `hoocode-agent-types/src/lib.rs` (21 dependents), then time `cargo nextest run -p hoocode-code-subagents --no-run`; also `hoocode-ai-types` (35 dependents). Record the numbers with the date in the baseline table above |
| EN-29 | Built 2026-12-03: first SessionStart hook. Container toolchain at session start | S | None (part of P0) | The 1.100.0 toolchain came without a working cargo on 2026-12-03, so the warm-up failed and every cargo command needed `+stable`. Add `scripts/dev/ensure_toolchain.sh` to the SessionStart hook before the warm-up: if `cargo -V` fails, run the reinstall from `docs/backlog.md`. Exit 0 on failure, like `ensure_nextest.sh`. Better still, put the toolchain install in the cloud environment's setup script, so the container starts with it |
| EN-30 | Fewer test binaries to link | M | After EN-5, only if linking is over 30% of an incremental `nextest --no-run` | Each crate can have two test binaries: the lib unit tests and `tests/it`. Options in order: mold on Linux (EN-5); fold `tests/it` of very small crates into unit tests; `test = false` on crates whose lib has no unit tests, so no empty binary is linked. Measure each; keep only what moves number C |
| EN-31 | Built 2026-12-03. Step 0 proved in a cloud container: (a) same commit, 0 units compiled for `nextest --no-run` and clippy; (b) an edit to `hoocode-tui-fuzzy` rebuilt it and its 9 dependents, exactly `cargo tree -i`; (c) a checkout of a commit older than the cache (43 Rust files differ, three merged crates back) rebuilt 33 of 33 expected crates and 6117 tests passed. Asset 1.1 GB gzip (4.2 GB unpacked, test and clippy units). First real hit needs `dev-cache.yml` on `main`. Hoocode units and test binaries in `dev-cache` | M | After EN-16 | `dev-cache.yml` packs all of `target/debug/build` (and `deps`, `.fingerprint` on an older cargo) from `nextest --no-run` and clippy, and writes the commit into the archive as `dev-cache.commit` and into the release notes. The key is unchanged (rustc plus the third-party part of `Cargo.lock`). `dev_cache.sh fetch`, only right after a fresh unpack: read `dev-cache.commit`, `git fetch --depth=1 origin <sha>` if missing (on failure every file counts as changed, the old behaviour), CHANGED = `git diff --name-only <sha> HEAD` plus `git status --porcelain` (untracked included); tracked files not in CHANGED get 2000-01-01, CHANGED files get now. `pack` fails over 1.8 GiB (GitHub allows 2 GiB per asset); if it grows past that, split into two assets (third-party, hoocode) or drop the clippy units first. gzip stays (the cloud image has no zstd). A `-p` build still recompiles about 10 third-party crates with another feature set (EN-20, waits on cargo feature unification). Mac cache added the same day (see Decisions): the key now carries the host and a hash of `CARGO_HOME`; not yet measured on the Mac |

### Not doing

- Copying code, schemas or generated types from non-MIT projects.
- `anyhow` or `thiserror`.
- A remote sccache bucket for dev machines, until there is a bucket and its credentials are set as environment secrets. CI uses sccache on the GitHub Actions cache (EN-17); cloud sessions use the `dev-cache` download (EN-16).
- Publishing hoocode crates to crates.io or a private registry to speed up builds: cargo compiles downloaded source again. Compiled output is shared instead (EN-16, EN-17).
- A cargo feature that builds without wasmtime. The caches pay its cost.
- A crypto provider other than ring once EN-18 lands.
- cargo-hakari (no measured thrash), bacon in the agent loop (it contends for the build lock), rust-analyzer in `rust-toolchain.toml`, the Cranelift backend, nightly `-Z threads`, a `CARGO_BUILD_JOBS` cap (until OOM during linking).
- wasmtime outside its owner crate.
- More crate splits for build speed.
- A blanket `[profile.dev.package."*"]` override.
- Per-merge or nightly binaries. npm postinstall scripts. Yarn Berry 2+ support.
- crates.io publishing. `fd` and `rg` as external search binaries.
- Env aliases for the pre-rename prefixes. hoocode does not edit `.gitignore` files.
- Quarantining flaky tests.
