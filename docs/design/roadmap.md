# Roadmap

Status (2026-12-03): one plan for all areas. Build speed (EN-16 to EN-31, designed 2026-12-03) is the user's priority and sits at the top of Next. Then PL-17 (tool identity, option D). It replaces the core, TUI, and themes and keybindings plans. 112 open rows in the area docs' Open tables, 12 of them marked Done. This plan lists 37 next, 13 need a user decision, 51 deferred behind a trigger or gate.

Rule: when the user asks to implement, ask which item first. The top of Next is the recommendation.

## Built

| Area | What is built | Doc |
|---|---|---|
| Engineering | Done bar and agent loop. CI jobs and guards. nextest profiles. Release pipeline with four channels (archives, curl installer, npm, PyPI). SessionStart hook (nextest, prune, warm-up). 2026-10 | [README.md](README.md) |
| Names and migration | Milestones 0a to 0d: trimmed crates, rename to hoocode, `~/.hoocode`, `HOOCODE_` only, `.agents` read-only. 2026-10 | [README.md](README.md) |
| Reliability | Milestone 1: rpc fails closed, `text_slice`, panic audit, 9 fuzz targets, macOS test job, in-process `@file` walk. 2026-10 | [runtime.md](runtime.md) |
| Runtime | One io runtime, three lanes, caps, watchdog, ordered shutdown, panic hook, memory limits, release profile, idle budget. Milestones 2, 5 and 10. 2026-10 | [runtime.md](runtime.md) |
| Agent tools | Read, Shell, Edit, Write, CodeSearch, AskUserQuestion, DocSearch, TodoWrite, background shell. Web tools are a flag only. Milestone 3. 2026-10 | [agent.md](agent.md) |
| Models | `scopedModels` with effort, categories and aliases. Subagents use scoped models. 2026-10 | [agent.md](agent.md) |
| Scheduler and `/loop` | Cron store, `/loop` forms, `/loop auto`, late-fire rule. Milestone 7. 2026-10 | [agent.md](agent.md) |
| Extras | Daily version check, `hoocode update`, turn chime. Milestone 8. 2026-10 | [agent.md](agent.md) |
| MCP client | rmcp, stdio and Streamable HTTP, folder trust, OAuth with PKCE. Milestone 4. 2026-10 | [agent.md](agent.md) |
| Plugins | Agent Plugins 1.0 load and install, `/plugin`, opt-in model tools. Milestone 6. 2026-10 | [plugins.md](plugins.md) |
| App server and rpc | Codex app-server wire format, approvals, scoped model and effort rules. 2026-10 | [agent.md](agent.md) |
| Subagents | Child processes, background by default, writer worktrees, caps, tree kill, ledger, 22 eval scenarios. Milestone 9. 2026-10 | [subagents.md](subagents.md) |
| TUI look | Declutter: plain words, status line, panes, outline, peek and full views, full screen by default. 2026-11 | [tui.md](tui.md) |
| TUI plan | T0 goldens, T2 subagent storage, T3 live attach, T4 panel tabs, T5 background shell. Phase S replaced by the declutter. 2026-10 | [tui.md](tui.md) |
| Themes | Five built-in themes, JSON tokens, user themes, hot reload. Plan T-1 to T-6. 2026-11 | [tui.md](tui.md) |
| Keybindings | Leader Ctrl+X, bare-letter lists, no Alt in defaults, grouped `keybindings.json`. Plan K-0 to K-10. 2026-11 | [tui.md](tui.md) |
| Single view | One row per tool call, click or Enter to expand in place; one pane grammar; yellow only for blocking. UI-21 + UI-22, phases P0–P6 on branch `feat/u21-u22`. 2026-11-07 | [tui.md](tui.md) |
| Subagent nudge | The loop header names the run's resume label; notice heads in `●`/`⊗` with dim words; the attach header takes `›` with `esc back`; a skill block is its bold name only. UI-1, 2026-11-08 | [tui.md](tui.md) |
| TUI consolidation | Bare keys type at the prompt; one expanded flag for click and enter; task-strip hints; notices join the task pane; colour semantics JSON. 2026-11-11 | [tui.md](tui.md) |

## Next

Ordered. Items with no trigger, or a met one. The approved performance order is kept (RT-1, RT-2 to RT-9, RT-10 and RT-11, rule debt RT-12 to RT-15, then RT-16). Small items from other areas are placed between them.

### Build speed (user priority, 2026-12-03)

Plan, numbers and phases: [README.md, Engineering, Build speed](README.md#how-it-works). Each step records numbers A, B and C before and after.

B1. [EN-29](README.md#open) Container toolchain at session start (S). P0. Done 2026-12-03.
B2. [EN-28](README.md#open) Baselines for numbers A, B and C (S). P0. Done 2026-12-03.
B3. [EN-16](README.md#open) Prebuilt dependency cache `dev-cache` for cloud sessions; step 0 proves cargo reuses the units (M). P1. Built 2026-12-03.
B4. [EN-17](README.md#open) sccache on the GitHub Actions cache in CI (S). P1. Built 2026-12-03.
B5. [EN-24](README.md#open) Skip Rust jobs on docs-only changes (S). P4, cheap, can go early. Built 2026-12-03.
B6. [EN-18](README.md#open) Drop aws-lc; ring is the one crypto provider (M). P2. Blocked by rmcp.
B7. [EN-20](README.md#open) Workspace dependencies and feature unification (S). P2. Built 2026-12-03 (unification itself waits on cargo).
B8. [EN-19](README.md#open) One HTTP stack, reqwest 0.13 (S). P2. Not taken: trust-store decision.
B9. [EN-21](README.md#open) Lift the provider registry out of the agent layer (M). P3. Partly built; agent-session edges next.
B10. [EN-22](README.md#open) Take the TUI off the subagent engine (M, Haiku subagent). P3. Needs a design.
B11. [EN-23](README.md#open) Merge three tiny crates (S). P3. Built 2026-12-03.
B12. [EN-27](README.md#open) Release: one macOS leg per arch (S). P4. Built 2026-12-03.
B13. [EN-25](README.md#open) Build tests once, run in two partitions, only if `test` is still over 150 s (S). P4.
B14. [EN-5](README.md#open) Re-measure, decide mold; then [EN-30](README.md#open) fewer test binaries if linking still dominates (M). P5.
B15. [EN-31](README.md#open) `dev-cache` also holds hoocode units and test binaries, with content-aware mtimes; a session rebuilds only crates changed since the cache commit (M). P1. Built 2026-12-03.

### Now

0. [PL-17](plugins.md#open) Tool identity separate from the model-facing name, option D (M). Phases: P2 core (`ToolOrigin`, names, selectors, collision diagnostics, tests, evals, `docs/user`, `docs/maps`, CHANGELOG); P2b (selectors in permission rules, the gate and relays by origin, malformed selectors refused, tests, evals); P3 plugin (`hoo-web-plugin`: `WebFetch` and `WebSearch`, renderer hint, wasm rebuild); P4 TUI (origin label, `toolExternal`, hint dispatch, goldens); P5 live end-to-end rerun (Tavily), incl. a subagent in json mode; P6 Opus review of the three branches before any PR. P1 is the design, 2026-11-19.
1. [RT-1](runtime.md#open) Responses tool-call routing fix (M). Correctness. First in the approved order.
2. [AG-11](agent.md#open) Verify the unchecked MCP, plugin and scope rules (S)
3. [RT-2](runtime.md#open) `--continue` picks the newest valid session (S)
4. [RT-3](runtime.md#open) `message_count()` and `has_messages()` (S)
5. [RT-4](runtime.md#open) `SessionManager` `by_id` index (S)
6. [RT-5](runtime.md#open) One process-wide HTTP client (S)
7. [SA-4](subagents.md#open) Re-run `--matrix` and `--soak 600` after the cancel and tree-kill rounds (S)

### Then

8. [UI-28](tui.md#open) Hard-coded keys into the keymap, and the scoped models category key (S). Done 2026-11-12 (a683043)
13. [RT-6](runtime.md#open) CodeSearch: compile term regexes once (S)
14. [RT-7](runtime.md#open) UserMessageComponent: render stamp at construction (S)
15. [RT-8](runtime.md#open) `ShellOutput` wait on a Condvar (S)
16. [RT-9](runtime.md#open) `MessageUpdate` sets dirty (S)
17. [RT-10](runtime.md#open) Approvals stop freezing the batch (L)
18. [RT-11](runtime.md#open) Tool progress: latest per call id (M)
19. [RT-12](runtime.md#open) SSE 16 MiB cap in provider decoders (S). Rule debt.
20. [RT-13](runtime.md#open) Cap unbounded channels outside the runtime (M). Rule debt.
23. [RT-14](runtime.md#open) LLM first-byte and idle deadline (S). Rule debt.
24. [RT-15](runtime.md#open) Compaction off io and tools (M). Rule debt.
25. [RT-16](runtime.md#open) Step 0: measured 10 and 15 turn baseline (S). Gates RT-17 to RT-20.
26. [RT-28](runtime.md#open) Input-thread panic restarts the reader (S)
27. [RT-33](runtime.md#open) Clear render caches on memory shed (S)
28. [RT-34](runtime.md#open) Test the hard-limit turn abort (S)
29. [RT-35](runtime.md#open) One tool output truncation default (S)
30. [RT-36](runtime.md#open) One `home_dir` (S)
31. [EN-1](README.md#open) Wire the Stop and PostToolUse hooks (S)
32. [EN-2](README.md#open) `[workspace.lints]` (S)
33. [EN-3](README.md#open) Hygiene job: `cargo machete` and `cargo deny` (S)
34. [EN-7](README.md#open) MSRV job on the `rust-version` MSRV (S)
35. [AG-3](agent.md#open) Delete the dead `packages` setting (S)
39. [AG-17](agent.md#open) Remove the `/learn` tip. The decision says no (S)
40. [AG-15](agent.md#open) Cron batch 2: one-shot persistence, busy guards, `/cd` split (M)
42. [EN-14](README.md#open) Point code comments and `clippy.toml` at the new design docs (S)
43. [EN-15](README.md#open) Drop dead `archive/` lines from `no_cortex.sh` (S)
44. [PL-20](plugins.md#open) agent-browser fixes AB-1 to AB-4 upstream, browser plan B0 (M). Independent of core work.
45. [PL-18](plugins.md#open) Tier C core: native plugin helpers, browser plan B1 (L). Done 2026-11-20 (branch `agent/pl18-core`).
46. [PL-19](plugins.md#open) Browser plugin `hoo-browser`, browser plan B2 and B3 (L). After 44 and 45.

## Needs a user decision

| ID | Question | Recommended answer |
|---|---|---|
| [EN-22](README.md#open) | TUI off the subagent engine: tui-app passes a snapshot to the widgets, or move the run-tail engine and inbox read model down? | Snapshot from tui-app (no shared statics in the widgets) |
| [EN-19](README.md#open) | Default trust set if reqwest moves to 0.13: OS store plus bundled roots, or bundled only? | Bundled only; OS roots stay opt-in |
| [EN-6](README.md#open) | Add a doctest step to CI, or drop the doctest rule? | Add the step for the crates that have doctests |
| [EN-9](README.md#open) | Fix `hoocode update` to print the command for the install method now? | Yes, now |
| [EN-11](README.md#open) | Build for Windows? | No. Wait until a user asks |
| [EN-13](README.md#open) | Run subagent fast evals on PRs that touch `hoocode-code-subagents`? | Yes |
| [RT-32](runtime.md#open) | Fix the frame-build tail from the bash block now? | No. Wait until the user asks |
| [AG-12](agent.md#open) | Wire `/goal` to `/loop auto`? | Not yet. Do it when someone asks for `/goal` |
| [AG-19](agent.md#open) | Remove `DocSearch` instead of indexing docs? | Decided 2026-11-07: yes, remove (with the single-view decision of 2026-11-07); code removal pending |
| [AG-20](agent.md#open) | Build semantic code search? | No. Keep the "not available" message |
| [AG-27](agent.md#open) | Add a CI step for the app-server schema check? | Yes, nightly and non-blocking |
| [SA-6](subagents.md#open) | Remove the unused `known_issue` mechanism? | Yes, with its report branch |
| [UI-7](tui.md#open) | OSC 11 auto theme: in scope, or drop? | In scope. Short timeout, then fall back to `COLORFGBG` |
| [UI-14](tui.md#open) | Remove the inline screen in the next release? | Yes |
| [UI-19](tui.md#open) | Take the held behaviour changes? | Not now. One commit each, when asked |

## Deferred (trigger)

| ID | Item | Trigger |
|---|---|---|
| [EN-4](README.md#open) | Highlight opt-level experiment | Measure with EN-5 |
| [EN-5](README.md#open) | Re-measure the build, decide on mold | After EN-2 and EN-4; also closes the build speed plan (B14) |
| [EN-10](README.md#open) | Remove the dead `publish_crates` input | Next edit to `release.yml` |
| [EN-12](README.md#open) | macOS signing | Users hit the browser warning, and an Apple Developer ID exists |
| [RT-17](runtime.md#open) | `parse_streaming_json`: repair once, byte scan | Measure first (RT-16) |
| [RT-18](runtime.md#open) | Responses text: drop the `current_item` mirror | Measure first (RT-16) |
| [RT-19](runtime.md#open) | Child JSON: text deltas to the coalescer | Measure first (RT-16) |
| [RT-20](runtime.md#open) | `transform_context` takes a slice | Measure first (RT-16): transcript copies at peak |
| [RT-21](runtime.md#open) | Speculative read-only start | Measure first: build only if it pays |
| [RT-22](runtime.md#open) | P1 follow-ups: CPU A/B, build time, `--version` | Measure first |
| [RT-23](runtime.md#open) | `hoocode-io` and `hoocode-bg` wakeup trace | Measure first: wakeup trace |
| [RT-24](runtime.md#open) | `MALLOC_ARENA_MAX=2` in subagent children | Measure first: CPU A/B and evals |
| [RT-25](runtime.md#open) | Session reads off the caller | Measure first: caller stall in a long load |
| [RT-26](runtime.md#open) | Streaming markdown re-lex: close-out | Measure first: callgrind (M4 gate) |
| [RT-27](runtime.md#open) | Remaining non-test `block_on` sites | After the runtime items close |
| [RT-29](runtime.md#open) | Panic hook output goes to the debug log | Real-tty check |
| [RT-30](runtime.md#open) | Real-TUI checks: UI stall, panic hook, terminal restore | Before the runtime items count as done |
| [RT-31](runtime.md#open) | Keystroke p99 under 16 ms: unexplained misses | A repeat of the miss |
| [RT-37](runtime.md#open) | macOS baseline and lane QoS | A macOS machine |
| [RT-38](runtime.md#open) | Windows `Shell` priority | Windows ships (not planned) |
| [AG-2](agent.md#open) | Decide MCP schema deferral | Measured token cost of MCP schemas |
| [AG-9](agent.md#open) | Publish the OAuth Client ID Metadata document | An OAuth MCP server needs CIMD |
| [AG-10](agent.md#open) | MCP conformance run and manual runs | Before MCP counts as done |
| [AG-13](agent.md#open) | `/grill` skips its questions in the loop | With AG-12 |
| [AG-14](agent.md#open) | Stale-lock fix with `flock` | Two processes take over one stale lock |
| [AG-16](agent.md#open) | Off switch for the three Cron tools | Measured token cost |
| [AG-18](agent.md#open) | Thinking escalation | A way to measure its effect |
| [AG-21](agent.md#open) | Un-defer MCP Apps | A tool the user relies on ships a `ui://` resource |
| [AG-22](agent.md#open) | app-server: WebSocket on TCP with a token | Remote clients |
| [AG-23](agent.md#open) | app-server: `item/tool/requestUserInput` | A client needs it |
| [AG-24](agent.md#open) | app-server: thread fork, archive and name | Client need |
| [AG-25](agent.md#open) | app-server: daemon, idle timeout, launchd | Headless use |
| [AG-26](agent.md#open) | app-server: profiles and worker processes | Multi-profile use |
| [SA-1](subagents.md#open) | Warm-pool evals: cap, reuse, cancel, stop | Next change to `warm.rs`, or before warm pool goes on by default |
| [SA-2](subagents.md#open) | Real-model trial of the brief and writer protocol | Before relying on writers in real work |
| [SA-3](subagents.md#open) | Review-agent Shell filter | A review agent runs another command in a real run |
| [SA-5](subagents.md#open) | Re-run queue saturation at root cap 12 | Next `--include-slow` run |
| [SA-7](subagents.md#open) | Evals for progress-stall, tool-stall and RSS limits | Before changing their defaults |
| [SA-8](subagents.md#open) | In-process child mode | A measured need for lower per-dispatch cost |
| [SA-9](subagents.md#open) | Group sweep misses a nested subagent's group | A leaked process seen in a run or soak |
| [SA-10](subagents.md#open) | Re-parented grandchildren are not found | A change to the re-parented jobs policy |
| [SA-11](subagents.md#open) | `maxOutputTokens` read only by Anthropic | A subagent truncates on a non-Anthropic model |
| [UI-12](tui.md#open) | Check the VS Code terminal does not take Ctrl+X | Manual check |
| [UI-13](tui.md#open) | Check `⊗` and `◉` on common fonts | Manual check |
| [UI-17](tui.md#open) | Windowed render API for the chat component | `/perf` shows the cost |
| [PL-13](plugins.md#open) | Notebook plugin | A user asks for notebooks |
| [PL-14](plugins.md#open) | Revisit hooks | Agent Plugins 1.1 final |
| [PL-15](plugins.md#open) | Second-consumer review | Two releases after PL-12 |
| [PL-16](plugins.md#open) | Plugin HTTP through an explicit HTTPS_PROXY (CONNECT) | A user behind an explicit proxy |

## Not doing

- Engineering: [README.md#not-doing](README.md#not-doing)
- Runtime: [runtime.md#not-doing](runtime.md#not-doing)
- Agent: [agent.md#not-doing](agent.md#not-doing)
- Subagents: [subagents.md#not-doing](subagents.md#not-doing)
- TUI: [tui.md#not-doing](tui.md#not-doing)
- Dropped: Copilot canvas, Skills over MCP, plugin update, package and publish tools, writing Claude plugin formats, `/mcp import`, rpc approval dialogs, semantic search part B, crates.io, Azure, `fd` and `rg`, the external-tools pane, and the extras marked No.
