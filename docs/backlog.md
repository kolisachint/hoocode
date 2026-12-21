# Backlog and handover

Status (2026-11-12): handover from the TUI session that worked the UI-25 to UI-34 rows and closed the roadmap TUI rows UI-15, UI-16, UI-18 and UI-20. `docs/wip/` is empty (the folder is absent). This is not the last TUI session. The plan stays in [design/roadmap.md](design/roadmap.md); the rules stay in [design/tui.md](design/tui.md). When this page and those disagree, they win and this page is stale.

Plugins v1 (2026-11-18): done and released. PL-1 to PL-12 shipped in hoocode v0.2.45 to v0.2.47 (PRs #189, #191, #192), webtools 0.7.0 from `kolisachint/hoo-web-plugin` (`plugin/`), listed in the pre-trusted `kolisachint/hoo-plugins`. Verified on the released binary against real sites: `hoocode install webtools@hoo-plugins`, HTTPS fetch and search (DuckDuckGo, Tavily) with `--ca-cert` or `NODE_EXTRA_CA_CERTS`, SSRF refusals, plugin debug lines only with `HOOCODE_DEBUG_AGENT_LOG=1`. Open for the user: tag `wit-v0.1.0` on 0102f060; apply hoo-web-plugin `ci/workflow-updates.patch` (needs `workflow` scope) and make its `release.yml` bump `plugin/plugin.json`. Deferred: PL-16 (plugin HTTP via explicit `HTTPS_PROXY`), PL-13 to PL-15. Notes: cargo 1.100 puts test binaries under `target/debug/build/<crate>/<hash>/`, so tests must not derive paths from `current_exe()` parents; abort tests on the faux provider must set `tokens_per_second` (unpaced streams race the abort on slow runners).

Plugins design session (2026-11-17, docs only): added [design/plugins.md](design/plugins.md). Decided: Agent Plugins 1.0 format; internal WASM tier (wasmtime 48 LTS, in-process, gate enforced) and external MCP tier; v1 is the webtools plugin, PL-7 to PL-12, gated by PL-7 (measure trimmed wasmtime and the toolchain bump; stop rule in plugins.md). Repos involved: hoocode, `kolisachint/webtools`, `web-plugins` and `hoocode-official-plugins` (the last two do not exist yet). Scratch measurement code is gone with the container; the numbers are in plugins.md.

Browser plugin design session (2026-11-19, docs only): decided the plugin tiers (A static future, B WASM, C native helper, C+ later), the tier C contract (MCP over Streamable HTTP on a Unix socket or Windows named pipe, one helper per session, per-agent tokens, declared tools, per-platform binaries) and the browser plugin (agent-browser as engine, one shared browser, a window and tabs per agent, Chromium headless default). All in [design/plugins.md](design/plugins.md): Tiers, Native tier contract, Browser plugin (with the locked plan B0 to B4), Decisions, PL-18 to PL-22. Next: PL-20 (agent-browser fixes in `kolisachint/agent-browser`) and PL-18 can start in parallel. Scratch measurement scripts are gone with the container; the numbers are in plugins.md.

Tier C native helpers docs (2026-11-20, docs only, branch `agent/pl18-core`): PL-18 is built on the branch; this session wrote only the docs. [design/plugins.md](design/plugins.md) Native tier contract now matches the build (reqwest `unix_socket` + rmcp, manifest `server` field, `binaryPath` > download > mcp.json `command`, tool origin and permission hints, EnsureHelper relay, lifecycle notifications; Windows not shipped), with dated 2026-11-20 Decisions rows D1–D6, tier C marked Built, PL-18 marked Done and B1 marked Done. [design/roadmap.md](design/roadmap.md) PL-18 marked done in the roadmap style. [user/configuration.md](user/configuration.md) documents `nativeHelpers.<plugin>.binaryPath`, the download dir, the hints and the shared-only subagent rule. CHANGELOG has an Unreleased tier C entry. `docs/maps/packages.md` regenerated. What remains: B0/PL-20 agent-browser fixes, B2 hoo-browser helper. Local test caveat: the user's `~/.hoocode/hoo-config.json` with skip_permissions true breaks 3 hoocode-code-permissions relay tests locally (tests do not isolate the config dir); pre-existing order-dependent flakes in hoocode-code-cli lib tests and hoocode-agent-mcp stdio_deadline_ends_a_slow_call, seen on base 861d5e11.

Detached sessions and auto names (2026-11-25, built, branch `claude/hoocode-detached-sessions-impl`, pushed, no PR): RT-39 auto session names ([design/runtime.md](design/runtime.md) Decisions) and SA-12 phase 1 ([design/subagents.md](design/subagents.md) Detached sessions and its 2026-11-25 Decisions rows). Checked: workspace clippy and nextest (6090), `scripts/eval/detached_evals.py` 9/9, `scripts/eval/subagent_evals.py` 24/24 (without `--include-slow`). Not checked: screen goldens (pre-release); a real model following a brief; what a detached child records when the follow view sends it SIGINT (print mode has no SIGINT handler, so the child dies without `detached_exit` and reads failed "exited without a result"; a handler that records "interrupted" is the fix); the eval's long-session handover is a short scripted one. Evals and replay tests set `autoNameSessions: false`, because a naming call takes a scripted mock turn.

Release 1.0.0 (2026-12-03, PR #212, tag `v1.0.0` on `3f8601bf`): the first stable release, 0.2.57 code with a `rust:major` bump. Shipped on every channel and checked by installing each one: GitHub archives with `SHA256SUMS`, npm (all 6 packages), PyPI and `install.sh`. The npm job first failed with E404 on PUT because `NPM_TOKEN` had expired. The user replaced the token and the failed job was re-run. Screen goldens had failed nightly since v0.2.43. There were two causes: RT-39 naming calls used up scripted turns in `scripts/tui/mockllm.py`, which now answers `NAMING_SYSTEM_PROMPT` with `mock-session` without using a turn; and the 951b8b3 palette had left the screen goldens stale. They pass on the branch but have not yet passed nightly on main. CHANGELOG: `release.yml` did not move `[Unreleased]` into a version, and the in-app changelog skips sections without a version, so 0.2.1 to 0.2.57 sit under `[0.2.57]`. Fixed 2026-12-21: `release.yml` now moves `[Unreleased]` into a new `## [x.y.z]` section with `scripts/bump_changelog.py` at bump time (no heading is added by hand), and the 1.0.9 to 1.0.21 entries that sat under `[Unreleased]` were restructured into their own version sections, each under the first release containing its change. The release skips the CI gates unless the PR carries `release:run-gates`, and the goldens run only nightly or by hand (`tui-parity.yml`, `workflow_dispatch` with `scenario=all`). Run them on the branch before merging a release PR. Omarchy: omarchy-pkgs#4080 PKGBUILD is pinned to 1.0.0 (fork `kolisachint/omarchy-pkgs` `agent/hoocode`, `31e2077`). omarchy#20809 is waiting on a maintainer. omarchy#21004 (Dropbox 16K-page guard) is waiting on the user's 16 KiB aarch64 check.

Build speed design session (2026-12-03, docs only, branch `claude/blissful-babbage-i1yrbw`): the user is fed up with compile and CI times. Three Haiku subagents measured CI (REST timings), the build graph (`--timings`, cold) and crate churn; the numbers are in [design/README.md](design/README.md) Engineering, "Build speed: baseline". The plan is EN-16 to EN-30 there, ordered in [design/roadmap.md](design/roadmap.md) "Build speed". Decided: "crates online" means compiled output stored online (a `dev-cache` prerelease for cloud sessions, sccache on the GitHub Actions cache in CI), not publishing source to a registry. Built the same day by Haiku lanes (CI, dev-cache, deps, restructure), merged and reviewed in the main session: EN-16, EN-17, EN-20, EN-21 (part), EN-23, EN-24, EN-26, EN-27, EN-28, EN-29. Not done: EN-18 (rmcp pulls aws-lc through reqwest 0.13 defaults), EN-19 (reqwest 0.13 changes the default trust set), EN-22 (needs a design), EN-25 and EN-30 (gates). For the user: protect `main` and require `ci-ok`; after merge, run `dev-cache.yml` by hand once so sessions get a hit. Seen once: `runtime::tests::transcript_thinking_order::a_plan_written_before_a_compaction_is_restored_on_resume` (code-cli) hung over 60 s, then passed (known order-dependent code-cli flakes, see 2026-11-20).

Build speed EN-31 (2026-12-03, branch `claude/bold-davinci-9ljip3`, on top of #214's branch until #214 merges): `dev-cache` now also packs hoocode units and test binaries, and `dev_cache.sh fetch` sets content-aware mtimes (unchanged files 2000-01-01, files changed since `dev-cache.commit` now), so a fresh session rebuilds only changed crates and their dependents. Step 0 proof and numbers are in the EN-31 row of [design/README.md](design/README.md). Found and fixed: cargo 1.100's build-dir layout (`target/debug/build/<pkg>/<hash>/`) broke #214's `pack` (it required `debug/deps`), made `fetch` treat a warm target as empty, and left `prune_target.sh` pruning nothing. The SessionStart warm-up of this session failed: rustup reported a `bin/cargo` conflict while installing 1.100.0 (the reinstall below fixed it). Still open from #214: EN-18 (rmcp 3.11 pulls aws-lc through reqwest 0.13 default features; open an upstream issue), EN-19 (reqwest 0.13 would make the OS store the default trust; user decision), EN-21 (`hoocode-code-agent-session` still uses the registry: `services.rs` default stream fn, `auto_name.rs`, `session.rs` cleanup; the chain is still 14 deep), EN-22 (needs a design; recommended: tui-app passes a snapshot to the widgets), EN-25 and EN-30 (gates not met). `fuzz/Cargo.lock` still lists the merged crates; refresh it only when touching fuzz. For the user: after merge, run `dev-cache.yml` by hand once. Same branch, later the same day: `ci-ok` now fails on any gate result but success or skipped (a `test-macos` job that never got a runner reported `abandoned` and passed the old check). Also on the user's request, a Mac cache: `dev_cache.sh` runs on macOS (no flock, sha256sum, numfmt or GNU stat needed), the key carries host and a `CARGO_HOME` hash, and `dev-cache.yml` has a `pack-macos` job that runs when the repository variable `DEV_CACHE_MAC_CARGO_HOME` is set. Not run on a Mac yet: the first `pack-macos` run and the first fetch on the Mac (fresh clone, empty `target/`) are the proof; if units still rebuild there, compare `CARGO_LOG=cargo::core::compiler::fingerprint=info` output.

CI and release cleanup (2026-12-04, branch `claude/bold-davinci-9ljip3`): after #215 and #216 (release pushes with `GH_TOKEN`, `--atomic`; `dev-cache` builds with `CARGO_INCREMENTAL=1`) and release v1.0.2 (needed two re-runs: no macOS runner), one label scheme and fewer moving parts, see [design/README.md](design/README.md) "Workflows and labels" and the 2026-12-04 Decisions rows. `ci:macos` opts a PR into macOS tests; `retry-no-runner.yml` retries jobs that got no runner, at most twice; one macOS job per release; `release-tag.yml` and the reserve workflows are gone; release gates are off by default (`release:gates`). The user renames the labels on GitHub after merge (old release labels keep working). Not yet seen running: `retry-no-runner.yml` and `ci-macos-label.yml` (they run from `main` only); watch the first stalled macOS job and the first `ci:macos` label. Same PR: a Linux laptop cache (`pack-linux-laptop`, repository variable `DEV_CACHE_LINUX_CARGO_HOME`), and `dev_cache.sh publish` prunes per host and `CARGO_HOME`; not run yet. Verified 2026-12-03 after the release: a fresh cloud session fetches the `dev-cache` in 51 s and the workspace test build then compiles 0 units.

How to use it: read "Start here", then do "Next session" top to bottom. Delete rows as they land.

## Start here

| Need | Where |
|---|---|
| TUI rules (keys, colours, panes, transcript) | [design/tui.md](design/tui.md) |
| Where each screen part lives in code | [maps/ui.md](maps/ui.md) |
| What each colour means, for agents | `crates/hoocode-code-tui-theme/color-semantics.json` |
| Keys for users | [user/keybindings.md](user/keybindings.md) |
| Subscription logins for users | [user/login.md](user/login.md) |
| Unfinished work, as patches | `docs/wip/` (delete each file when its work lands) |
| Done bar | `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run -p <touched crates>` |

Environment notes:

- The cloud container's pinned toolchain (1.100.0) may come without `cargo`. Fix: `rustup toolchain uninstall 1.100.0 && rustup toolchain install 1.100.0 --profile minimal -c rustfmt -c clippy`.
- Disk is about 30 GB free. One target directory is about 5 GB warm and grows to 15 GB. Two worktrees with a target directory each fit; three do not. Prune with `scripts/dev/prune_target.sh --apply --if-over 8 --target <dir>`.
- Never share one `CARGO_TARGET_DIR` between worktrees that build at the same time.
- One test fails only in a checkout with a long path (`tool_execution_component::parity::a_collapsed_read_shows_only_its_call_and_the_toggle_opens_it_whole`: the path wraps at 120 columns). It passes in `/home/user/hoocode`.
- Remote branch deletion is blocked for agents in the cloud session. The user deletes branches (list below).

How to spend less in the next session (the user asked for this):

- Two usage limits were hit in the 2026-11-11 session. The cause was long agent briefs, three-commit agents, and agents that each re-read the design docs and ran the workspace clippy.
- Give one agent one row. Name the files. Let it run `cargo clippy -p <crate>` and `cargo nextest run -p <crate>` only. Run the workspace checks once, at the end, in the main session.
- Do not start a parallel lane for fewer than three rows.
- Start from the patch. It holds real work.

## Next session: in this order

| Order | ID | Do | Size |
|---|---|---|---|
| 1 | Google logins | Live login for Gemini CLI and Antigravity: needs the user's OAuth client (step 3 under "Subscription logins"). Claude and ChatGPT passed live on 2026-11-12. | — |
| 2 | Non-tool blocks toggle | Check on the real binary in tmux, with mouse sequences, that thinking, notice and other non-tool blocks open and close. Only tool rows were checked (UI-25, UI-31). | S |
| 3 | Token `mcp` | No reader. The theme registry fills it, the schema lists it, and `color-semantics.json` marks it `legacy`, but nothing draws it. Decide: keep it or delete it. | S |
| 4 | Open TUI rows | UI-7, UI-12, UI-13, UI-14, UI-17 and UI-19 are still open in [design/tui.md](design/tui.md), each with its trigger or gate. | — |

## Done in this session (2026-11-12)

On branch `claude/great-maxwell-n95s34`. Not pushed, and no PR yet.

| Item | What changed |
|---|---|
| UI-25, UI-31 | One toggle for every block: a click, `enter` or `ctrl+x o` opens and closes it. Each block shows an open or closed indicator. The startup listing has a `Resources` header. (7a5905e) |
| UI-28 | The permission card, the interrupted-run row, settings and scoped models read their keys from the keymap. (a683043) |
| UI-27 | Space types into a non-empty settings search. (bd99349) |
| UI-26 | `/hotkeys` groups keys by where they act. (21a3f8a) |
| UI-32 | The selected row is bold in every pane, with no stray blank rows. (1484fe7) |
| UI-29 | Yellow only on what blocks the user. (1d105c1) |
| Schema drift | The theme schema lists every colour token once. `thinkingOff` to `thinkingXhigh` are removed; old themes still load. (613240f) |
| UI-34 | The golden-versus-design differences are worked through and the dialogs and notices follow the design. Decisions are dated rows in `tui.md`. (c17e401, 3024e3c) |
| UI-33 | A failed tool row names its reason for every tool. The screen goldens are refreshed. (37a1cca, 8c8cd38) |
| Roadmap rows | UI-15 (no exit summary), UI-16 (minus 2), UI-18 (the replay fixture stays: `crates/hoocode-code-main/tests/it/replay.rs` reads it), UI-20 (the 30 `*_ts*.rs` test files lost the `ts`). Recorded in `tui.md`. |

Known behaviour kept on purpose:

- Permission card: `y` and `n` answer at once while the reply is empty (decision 2026-11-05).
- Frozen rows keep the old palette after a theme change until they scroll out.
- At 100 columns the pinned hints push the cost and the session name off the status line.

## Subscription logins: what was checked

2026-11-12, on the user's laptop: Claude and ChatGPT passed live (saved logins, a prompt each, and the two `--ignored` live tests). Google was not run: it needs the user's OAuth client. The live run found two bugs, both fixed: every ChatGPT request crashed in 0.2.41 (rustls had no crypto provider for the WebSocket), and Anthropic rejected Claude Fable 5.2 for Claude Code 2.1.280 (pin raised to 2.1.322). The user's ChatGPT account is on the Go plan, which allows only `gpt-6-luna`, `gpt-5.6-luna` and `gpt-5.6-terra`; run the ChatGPT live test with `HOOCODE_CODEX_LIVE_MODEL=gpt-6-luna`. `gpt-6.1-sol` for `openai-codex` is in the catalog but not checked live.

| Stage | Claude (`anthropic`) | ChatGPT (`openai-codex`) | Gemini (`google-gemini-cli`) |
|---|---|---|---|
| Authorize URL, code exchange, token refresh | Mock test | Mock test | Mock test |
| Refresh on expiry through `AuthStorage::get_api_key`, real provider id | Mock test | Mock test | Mock test |
| Request headers and body for a subscription token, on the wire | Mock server | Mock server | Mock server |
| 401 and 403 | Mock server: fails at once with status and body | Mock server: one SSE attempt, `ChatGPT API error (401): …` | Mock server: one request, `Cloud Code Assist API error (401): …` |
| Callback port taken | Fails with the bind error | Warns, then paste | Fails with the bind error |
| Live login, live model call | Passed 2026-11-12 | Passed 2026-11-12 (Go plan) | Not run |

To finish on a machine with a browser and the accounts:

1. Claude: `/login` → Anthropic. Send one prompt with a Claude model. Then `ANTHROPIC_OAUTH_TOKEN=<token> cargo test -p hoocode-ai-provider-anthropic --test it -- --ignored oauth_tool_names_round_trip`.
2. ChatGPT: `/login` → ChatGPT (port 1455 free). Send one prompt with a model your plan allows. Then `HOOCODE_CODEX_LIVE_MODEL=<that model> OPENAI_CODEX_OAUTH_TOKEN=<token> cargo test -p hoocode-ai-provider-openai-codex -- --ignored live_handles_sse`.
3. Gemini: `/login` → Google (bundled client works; optionally set `HOOCODE_GEMINI_CLI_CLIENT_ID` and `HOOCODE_GEMINI_CLI_CLIENT_SECRET` for your own client), send one prompt with a `gemini-*` model. Paid tiers also need `GOOGLE_CLOUD_PROJECT`.
4. For each: restart hoocode and send a prompt again. After the token's expiry, send again.

Open auth notes: the pinned Claude Code version is `2.1.354`, the latest on 2026-12-21 (refresh rule in `agent.md`). Anthropic gates new models on it: Opus 5.6 and Sonnet 5.6 need 2.1.354 or newer. Not checked live: the two 5.6 models and the `thinking-binding-controls-2026-08-01` header on a subscription login. `docs/user/login.md` is not in the site's sidebar until the site repo adds it. The ChatGPT retry loop still retries other 4xx errors such as 400.

## Branches the user can delete

Agents cannot delete remote branches in the cloud session. Checked against `main` on 2026-11-11.

- Merged, nothing unmerged: `claude/design-docs-unified`, `claude/ecstatic-archimedes-ej8zwn`, `claude/haiku-agents-concurrency-72r3pt`, `claude/themes-keybindings-design-nwqgis`, `claude/upbeat-pasteur-n4rk4m`, `tui-visual-overhaul`, `dependabot/cargo/rand-0.10.3`, and, after this PR merges, `claude/festive-gauss-q4m0lg` and `claude/great-maxwell-n95s34`.
- Superseded by this PR or by `main`: `agent/responses-parallel-args` (#171, fixed on `main` in 888eccac), `agent/shell-exit-chip` (#172, the single view replaced it), `fix/tui-goldens-version-mask` (#170, harness fix taken by hand), `bot/models-sync` (#167), `dependabot/cargo/cargo-minor-patch-1575fb4005` (#180), `dependabot/cargo/sha2-0.11.1`, `dependabot/cargo/jsonwebtoken-11.1.0`, `dependabot/cargo/jsonschema-0.60.2`.
- From before the history restart (no common base with `main`, last commit 2026-10-09 to 2026-10-29): `agent/muse-integrate`, `agent/ui-prompt-fixes`, `ci/models-sync-use-gh-token`, `claude/all-next-2026-10-14`, `claude/core-step1-reliability`, `claude/design-system-extraction-6t4r9r`, `claude/fix-agent-loop-registry-flake`, `claude/fix-bash-idle-tick-flake`, `claude/friendly-wozniak-ek34vd`, `claude/tui-next-2026-10-14`, `claude/website-who-code-updates-t75o9t`, `dependabot/cargo/cargo-minor-patch-5854e3a6c1`, `dependabot/cargo/crossterm-0.29.0`, `dependabot/cargo/fancy-regex-0.19.2`, `dependabot/github_actions/actions/setup-python-7`, `docs/readme-landscape-demo`, `docs/v2-trailer`, `feat/footer-toolcalls-cleanup`, `fix/app-server-scoped-models`, `fix/fuzz-build-target`, `fix/ui-row-reclaim`. Look once before deleting the two `docs/` branches: they hold README media.
- Keep: `main`, `dependabot/cargo/windows-sys-0.61.2` (#163, open).

## Prompt for the next session

```text
Continue the TUI work. Read CLAUDE.md, then docs/backlog.md. Do the table
"Next session: in this order", top to bottom, as far as the budget allows.
docs/wip/ is empty, so no row starts from a patch.

How to work:
- Spend little. One Haiku agent per row, a short brief that names the files,
  crate-level clippy and nextest only. Run the workspace checks once at the
  end yourself. Use a stronger model only for row 1 or after two failures.
- One checkout unless three or more independent rows are ready.
- Keep the design. Colours follow color-semantics.json. At the prompt a bare
  key always types.
- Record each decision as a dated row in tui.md. Delete each docs/wip patch
  and each backlog row when its work lands.
- Finish with CHANGELOG, one PR labelled rust:patch, merge, and watch CI and
  the release until green.
```
