# Package map

What each crate does, who uses it, and where to make a change. Snapshot of 2026-10-08, after the deletions in
the 2026-10-08 crate decision: 68 crates (65 after the deletions, plus `runtime`, added in Concurrency phase 1, and `agent-mcp` and `code-mcp`, the MCP client and its discovery and trust ([agent.md](../design/agent.md)); 76 before; see
[Deleted](#deleted-2026-10-08)). In step 0 the crates
become `hoocode-*` and the binary `hoocode`
([design README](../design/README.md), Engineering); this page is regenerated
then. The UI side is mapped in [ui.md](ui.md).

**Keep this current.** Add, delete or rename a crate → update this page in the same
commit. A generator script with a CI staleness check replaces the tables in the first
coding session (see Upkeep).

## The binary, top down

```
code-main (bin `hoocode`)
  └─ code-cli ── parses args, picks a mode, wires the session (runtime.rs)
       ├─ interactive → code-tui-app ── code-tui-widgets, code-tui-selectors, code-tui-theme, code-modes (skip-permissions flag),
       │                                code-tui-keybindings → tui-* library
       ├─ print / json → code-cli (`print`)
       ├─ rpc         → code-rpc (also how subagent children talk to the parent)
       └─ app-server  → app-server, app-server-protocol (hoobot, Codex TUI)
  all modes → code-agent-session (AgentSession: one agent's lifecycle)
                ├─ agent-core → agent-loop (turns, parallel tools) → ai-registry → ai-provider-*
                ├─ agent-session / code-session (session files, tree)
                ├─ agent-compaction
                ├─ code-tools (bundle) → code-tool-bash, code-tools-fs, code-tools-optin,
                │                        code-tool-api
                ├─ code-subagents (pool, warm pool, child processes, ledger)
                ├─ code-resources (skills, prompts, slash commands, agent defs, AGENTS.md)
                ├─ code-modes, code-permissions (ask/plan/build, approvals)
                └─ code-settings, code-paths, code-auth, code-models
```

Layering: `ai-*` knows nothing of agents; `agent-*` knows nothing of the coding agent;
`code-*` is the product; `tui-*` is a UI library with no agent knowledge.
`scripts/ci/dep-firewall.json` keeps volatile third-party crates in their owner crate.

## Where to change things

| To change… | Start in |
|---|---|
| A CLI flag or mode | `code-cli` (`args.rs`, `runtime.rs`) |
| The home directory, and `~` in shown paths (one policy, decision 28) | `home` (`hoocode-home`): `home_dir`, `shorten_path` |
| The system prompt | `code-prompts` (`system_prompt.rs`) |
| A built-in tool | `code-tool-bash`, `code-tools-fs`, `code-tools-optin`; registration in `code-tools` |
| The web tools (`WebFetch`, `WebSearch`) and the built-in browser: switches, the plugins they replace | `code-cli` `bundled.rs`; the tools in `code-tool-web` and `code-browser` ([plugins.md](../design/plugins.md#built-in-web-and-browser)) |
| The `Image` and `Video` tools: where they are on, which model they use | `code-cli` `runtime.rs` (`media_tools_wanted`, `MediaModels`), `code-models` `resolver.rs`; the tools in `code-tool-image` |
| The Cron tools (CronCreate, CronList, CronDelete), the schedule store, the cron matcher | `code-scheduler`; registered in `code-cli` `runtime.rs` `custom_tools`; fired by `code-tui-app` `mode/events.rs` `tick_scheduler`; the Schedule rows of the task panel: `rows.rs` ([agent.md](../design/agent.md)) |
| How a tool looks in the transcript | `code-tui-widgets/src/tools/` ([ui.md](ui.md)) |
| How a dialog, picker or card pane looks (title chip, rows, input row, hint row, split list \| detail, monochrome borders, pane colours) | `code-tui-widgets/src/pane.rs` (`Pane`, `PaneStyle`); pickers map onto it through `console.rs` (`Console`), cards through `card_frame.rs` (`render_card`) ([ui.md](ui.md#pickers-and-dialogs)) |
| A slash command | list: `code-resources/src/slash_commands.rs`; handler: `code-tui-app/src/mode/commands.rs` `run_builtin_command` |
| Screen goldens: the scenarios, the mock LLM | `scripts/tui/` (`goldens.py`, `mockllm.py`, `scenarios/`); component goldens use the `tui-render` feature `golden` ([ui.md](ui.md)) |
| Transcript render cache: a `Container` keeps each child's lines under the child's `render_stamp` (a stamp changes with every `&mut` mutator; none while a clock or registry is read) and draws only changed children; debug builds redraw each hit and assert equality (`HOOCODE_RENDER_CACHE_CHECK=0` off). Theme changes bump `bump_render_epoch` | `tui-render` (`component.rs`: `Component::render_stamp`, `Container`, `Rendered`); stamps in `tui-components` (`Spacer`, `Text`) and `code-tui-widgets` (`AssistantMessageComponent`, `ToolChainComponent`, `ToolExecutionComponent`, `MissionHeader`, `LandingLine`, `PeekOnly`); epoch bump in `code-tui-theme` (`registry.rs`); a resumed history freezes all but the newest `LIVE_TOOL_WINDOW` blocks (`mode/transcript.rs`, `render_session_context`) |
| Terminal writes (the `hoocode-term-out` thread, one frame in flight), input batching, SIGWINCH, SIGTERM and SIGHUP | `tui-terminal` (`output.rs`, `interrupt.rs`), `tui-render` (`tui.rs`), `runtime` (`signals.rs`: `watch_sigwinch`, `watch_terminate`); [runtime.md](../design/runtime.md) Phase 2 |
| Ctrl+C fast path and emergency exit, the ESC timer (no thread on Unix), the UI heartbeat, the panic hook (restore, flush, log, chain) | `tui-terminal` (`interrupt.rs`, `stdin_hub.rs`, `panic_hook.rs`); the UI beats and sets the hook in `code-tui-app` `run`; the panic hook is installed in `code-tui-app` `mode/mod.rs` `install_panic_hook`; [runtime.md](../design/runtime.md) Phase 2 |
| Herdr support: inside a Herdr pane (`HERDR_ENV=1` + `HERDR_PANE_ID`, `HERDR_BIN_PATH`, `HERDR_SOCKET_PATH`), the interactive mode reports `working` / `idle` / `blocked`, the resume command (`hoocode --session <id>` for a file in the launch cwd's default session dir, else the absolute path) and a release on quit through `"$HERDR_BIN_PATH" pane report-agent` / `release-agent`; never in print, RPC or subagent runs, not on SIGTERM/SIGHUP (Herdr keeps the resume command) | `code-tui-app/src/herdr.rs` (pure env/argv/seq/dedupe core, `Reporter`, `CliTransport` thread that sends only the latest report, in a new session, 2 s kill; the release goes through it, cuts a report in flight short and waits 500 ms; only a user quit releases); polled once per loop pass by `sync_herdr` in `mode/events.rs`, created and released in `mode/mod.rs` `run`; tests `tests/it/herdr.rs` (fake CLI script) |
| Shell pipes read by async tasks on `hoocode-io` (no thread per pipe) | `code-tool-bash` (`operations.rs`) |
| Background shell jobs: `Shell` with `run_in_background`, the job registry and its logs, `ShellOutput`, `ShellKill` (`enableBackgroundShell`, on by default; never in a subagent) | `code-tool-bash` (`jobs.rs`, `job_tools.rs`; each job is a Shell-tab row, `set_task_rows`, T5.3; a job's stdout and stderr are its log file, with no pipe); the session's registry is built in `code-cli` `runtime.rs` (`background_job_registry`); completion notices reach the model in `code-agent-session` `services.rs` (`transform_context`, `JobNotices`); an idle agent is woken by `AgentSession::job_wake_pending` (`session.rs`; the generic `JOB_WAKE_MESSAGE`), called by the TUI's `tick_job_wake` (`code-tui-app` `mode/events.rs`); `ShellOutput` takes `wait`/`timeout_ms` (`JobRegistry::wait_for_exit`), and a subagent handle or `job-N` id given to the wrong output tool is refused (`job_tools.rs`, `code-subagents` `tools.rs`) |
| Child processes with no controlling terminal (`Shell` commands, background jobs, subagent children, harness exec, extension exec, MCP stdio servers and `!cmd` config values run in a new session, so an interactive shell such as `zsh -i` cannot take the terminal's foreground and stop the TUI with SIGTTIN/SIGTTOU; the external editor keeps the terminal on purpose) | `runtime` (`child.rs`: `spawn_in_new_session`), `code-tool-bash` (`operations.rs`: `ProcessSession`), `code-subagents` (`runner.rs`), `agent-harness` (`env.rs`), `code-agent-session` (`exec.rs`), `agent-mcp` (`stdio.rs`), `code-models` (`config_value.rs`); tests in `code-tool-bash` and `code-subagents` `tests/it/tty.rs` |
| Resume after a stop hoocode did not ask for (SIGTTIN/SIGTTOU or an outside SIGTSTP, then `fg`): raw mode, Kitty flags and a full redraw come back | `runtime` (`signals.rs`: `watch_sigcont`), `code-tui-app` (`suspend.rs`: `note_sigcont`, `resume_after_external_stop`; `mode/commands.rs`: `tick_external_resume`; watch installed in `mode/mod.rs` `run`) |
| Kitty-protocol display of JPEG/WebP/GIF tool images: converted to PNG off the UI thread when their block is on screen (EXIF applied, 1200 px cap, max 2 at once), cached in memory only for the session (no eviction; freed on session switch); the `[Image: ...]` line stays until converted or forever on failure | `code-media` (`convert_image_to_png`, 256 MiB decode limit); `code-tui-widgets` (`render_utils.rs`: `KittyImageStore`, `image_plan_keyed`, `kitty_image_needs`); `code-tui-app` (`mode/kitty_images.rs`: `pump_kitty_images`, `KittyImageConverted`); full-screen interactive mode only |
| Turn logic, parallel tool calls; background tool runs (a run idling on them wakes on a queued message, `message_queued`, set by `agent-core` `steer`/`follow_up`) | `agent-loop` |
| Session file format | `agent-session` (entries, storage), `code-session` (manager) |
| Session lock (SA-12): one writer per session file, `<file>.lock` with the pid, `flock` via `File::try_lock`; a manager without the lock is read-only; per-entry flush for detached runs | `code-session` (`lock.rs`; `manager.rs` `claim_session_file`, `set_flush_each_entry`); refused at start in `code-cli` `runtime.rs` `initial_session_manager`, on switch in `code-agent-session` `runtime.rs` (`RuntimeError::SessionInUse`) |
| Detached sessions (SA-12): the `SessionSpawn` tool (brief check, facts, child file, spawn, reaper), the child's `detached_exit` entry, the status reader; the registry of the sessions this session spawned (`record_spawn`, `spawned_sessions`, `replace_spawned_sessions`) and the parser of the spawn result (`parse_spawn_result`) in `code-subagents` (`detached_child.rs`, recorded by `SessionSpawn` after the spawn, rebuilt from the open session's results in `code-tui-app` `mode/detached.rs`); the Detached tab of the task panel in `code-tui-widgets` (`task_panel.rs`) | `code-cli` (`detached.rs`; registered in `runtime.rs` `custom_tools`, never when `HOOCODE_DETACHED`, depth > 0 or a task child); `runtime` (`child.rs` `spawn_detached_session`: `setsid`, SIGHUP ignored); `code-permissions` (`describe_session_spawn`, the approval text); `code-session` (`detached.rs` `detached_status`); park: `code-permissions` (`ApprovalChannel::Detached`, `Verdict::Park`, the gate's park handler), `code-cli` `detached.rs` (`parked_call_data`, `park_handler`, exit code 3) |
| Parked call resume (SA-12 row 4b): the open parked call of a session, its answer (resolve: run once, deny, or `Not run` for the other calls of its message), and the run's continue | `code-agent-session` (`parked.rs`: `open_parked_call`, `parked_call_target_changed`, `resolve_parked_call`, `continue_run`); the print run's continue with no prompt in `code-cli` `runtime.rs` (`run_print_body`); the detached child command and spawn (`child_command`, `child_command_continue`, `spawn_detached`) in `code-subagents` (`detached_child.rs`) |
| Auto session names (RT-39): when a run names its session, the naming model and prompt | `code-agent-session` (`auto_name.rs`; triggers in `session.rs` and `compaction.rs`); the mode per run in `code-cli` `runtime.rs` (`resolve_auto_name`); `session_info.source` in `agent-session` `entry.rs` |
| Session file writes (queue caps, flush barriers, the `hoocode-session-io` thread) | `runtime` (`session_io.rs`); `code-session` `manager.rs` `persist` and `rewrite_file` queue the writes ([runtime.md](../design/runtime.md) Phase 3) |
| Compaction | `agent-compaction` |
| Subagents | `code-subagents` (see `docs/design/subagents.md`); a run's live activity for the UI (coalesced text deltas, the bounded tail, Agent call to run lookup) in `live.rs` ([tui-activity.md](../design/tui-activity.md) T3.1); a child with no screen asks its parent to clear a gated call over its pipes (`clearance_request` on stdout, `clearance_response` on stdin; the child's `ChildRelay`, the pool's relay hook, `instance::set_clearance_relay`) in `clearance.rs` |
| MCP client: connect to a server, list and call its tools, progress, caps, tool names, OAuth | `agent-mcp` (`hoocode-agent-mcp`; the only crate that depends on `rmcp`; `oauth.rs`; see [agent.md](../design/agent.md)) |
| MCP servers in a session: start the trusted ones in the background, `mcp__<server>__<tool>` tool definitions, shutdown | `code-agent-session` `mcp.rs` (`McpHub`); attached in `code-cli` `runtime.rs` (`attach_mcp`, `mcp_wanted`); synced at each turn in `session.rs`; the MCP rows of the task panel (server state, in-flight calls, login and abort): `mcp_rows.rs` |
| Where a tool comes from (built-in, plugin WASM, MCP, an app-server client: `ToolOrigin`) and the selectors that match it (`plugin:`, `mcp:`, a name) | `agent-types` (`tool_origin.rs`); carried by `ToolDefinition` (`code-tool-api`) and `AgentTool`, and reported by `AgentEvent::ToolExecutionStart`. Names: `agent-mcp` (`naming.rs`) for MCP, `code-cli` (`ext_tools.rs`) for plugin tools; collisions: `code-agent-session` (`admit_new_tools`, `refresh_tool_registry`, `set_client_tools` in `session.rs`); `--tools` matching: `tool_listed` |
| A model provider | `ai-provider-<name>`, registered in `ai-registry` |
| A login flow | `ai-oauth-<name>`, stored by `code-auth` |
| The model list | `ai-models` (`catalog`, `data/models.json`, generated from models.dev by `hoocode-models-sync`; hand rules in `data/overrides.json`), `code-models` (models.json) |
| Settings keys | `code-settings` |
| Config paths, env prefixes | `code-paths` |
| MCP server discovery, `mcp.json` precedence, folder and plugin trust, `/mcp` states | `code-mcp` (`config.rs`, `trust.rs`, `discover.rs`); design in [agent.md](../design/agent.md) |
| Permissions and modes | `code-permissions`, `code-modes` |
| Themes (`dark`, `dusk`, `high-contrast`, `light`, `paper`, `auto`; pane/chip tokens); `themes/defaults/` copies written after an upgrade | `code-tui-theme` (`defaults.rs`, `refresh_theme_defaults`, called at interactive startup in `code-tui-app/src/mode/mod.rs`) |
| Screen frame: start header, prompt row, status line (scroll and search bars included), transient rows | `code-tui-app` (`start_header.rs`, `prompt_row.rs`, `status_line.rs`, `transient_lines.rs`, wired in `mode/mod.rs` and `mode/chrome.rs`); the pinned status row goes in place of the bottom's last row via `tui-render` `Tui::set_scroll_status_in_bottom` |
| Key bindings | `code-tui-keybindings` (app), `tui-keys` (parsing) |
| Threads, the io runtime, `run_blocking`, channel caps, parallel-tool cap, the ordered shutdown (`run_ordered`, timed steps) | `runtime` (`runtime.rs`, `threads.rs`, `limits.rs`, `shutdown.rs`; the exit path's steps are in `code-tui-app` `mode/shutdown.rs`); the only crate that builds runtimes, threads or channels ([runtime.md](../design/runtime.md)) |
| `performance.*` settings | `code-settings` (`manager.rs` getters), caps in `runtime` (`limits.rs`) |

## All crates

"Used by" counts workspace crates that depend on it (not dev-deps). Lines are
`src/` / `tests/`. The tables below are generated by `scripts/maps/packages.py`,
which rewrites only the part between the markers. The Status column is hand-edited
in those tables; the generator keeps each crate's Status by name.

<!-- BEGIN generated: packages -->
### Runtime and leaves (`runtime`, `home`)

| Crate | Does | Used by | src / tests lines | Status |
|---|---|---|---|---|
| `home` | The user's home directory and `~` display: one policy for every hoocode crate | 11 | 153 / 0 | keep |
| `runtime` | Threads, runtimes, blocking pool, channels, watchdog and memory limits for the hoocode process: the only crate that builds them | 26 | 2330 / 1325 | keep |

### AI: models, providers, logins (`ai-*`)

| Crate | Does | Used by | src / tests lines | Status |
|---|---|---|---|---|
| `ai-env` | Environment and API key handling for hoocode AI | 9 | 356 / 0 | keep |
| `ai-models` | LLM model registry and discovery for hoocode AI | 13 | 466 / 429 | keep |
| `ai-oauth` | OAuth core for hoocode AI: types, PKCE, callback server, provider registry | 7 | 1084 / 0 | keep |
| `ai-oauth-anthropic` | Anthropic (Claude Pro/Max) OAuth flow for hoocode AI | 1 | 544 / 0 | keep |
| `ai-oauth-github-copilot` | GitHub Copilot OAuth device flow for hoocode AI | 1 | 675 / 0 | keep |
| `ai-oauth-google` | Google Cloud Code Assist OAuth flows (Gemini CLI, Antigravity) for hoocode AI | 1 | 1506 / 0 | keep |
| `ai-oauth-openai-codex` | OpenAI Codex (ChatGPT Plus/Pro) OAuth flow for hoocode AI | 1 | 666 / 0 | keep |
| `ai-provider-anthropic` | Anthropic provider for hoocode AI | 1 | 2963 / 526 | keep |
| `ai-provider-faux` | Faux / test provider for hoocode AI | 0 | 931 / 816 | test provider (dev-dep only) |
| `ai-provider-google` | Google Gemini provider for hoocode AI | 2 | 3388 / 112 | keep |
| `ai-provider-google-gemini-cli` | Google Cloud Code Assist (Gemini CLI / Antigravity) provider for hoocode AI | 1 | 1817 / 0 | keep |
| `ai-provider-openai` | OpenAI-compatible and REST image providers for hoocode AI | 1 | 5370 / 808 | keep |
| `ai-provider-openai-codex` | OpenAI Codex (ChatGPT subscription) Responses provider for hoocode AI: SSE and WebSocket transports | 1 | 2770 / 0 | keep |
| `ai-provider-openai-responses` | OpenAI Responses API provider for hoocode AI | 2 | 2799 / 0 | keep |
| `ai-registry` | API provider registry for hoocode AI: dispatches streams on model.api | 3 | 320 / 3075 | keep |
| `ai-sse` | Server-Sent Events decoder shared by the hoocode AI providers | 2 | 216 / 12 | keep |
| `ai-stream` | Streaming response utilities for hoocode AI | 14 | 600 / 0 | keep |
| `ai-types` | Shared types for hoocode AI | 41 | 1422 / 0 | keep |
| `ai-util` | Shared utilities for hoocode AI: JSON repair, hash, headers, sanitization, overflow detection | 16 | 4058 / 163 | keep |

### Agent runtime (`agent-*`)

| Crate | Does | Used by | src / tests lines | Status |
|---|---|---|---|---|
| `agent-compaction` | Session compaction for hoocode agents | 3 | 1484 / 1355 | keep |
| `agent-core` | Core agent runtime for hoocode agents | 2 | 2050 / 0 | keep |
| `agent-harness` | Agent harness for hoocode agents | 5 | 3312 / 1085 | keep |
| `agent-loop` | Agent loop for hoocode agents | 1 | 4367 / 424 | keep |
| `agent-mcp` | MCP client for hoocode agents on rmcp: stdio and Streamable HTTP servers, tool calls with progress, caps and deadlines | 3 | 2289 / 2053 | keep |
| `agent-session` | Session trees for hoocode agents: entry format, storage, repositories | 2 | 2414 / 0 | keep |
| `agent-types` | Shared types for hoocode agents | 26 | 2200 / 0 | keep |

### Coding agent (`code-*`, `app-server*`)

| Crate | Does | Used by | src / tests lines | Status |
|---|---|---|---|---|
| `app-server` | hoocode app-server: Codex app-server protocol over stdio and a Unix socket | 1 | 4731 / 3405 | keep |
| `app-server-protocol` | Wire types for hoocode's app-server (Codex app-server protocol compatible) | 1 | 1962 / 0 | keep |
| `code-agent-session` | AgentSession: the agent lifecycle shared by the hoocode run modes | 8 | 10372 / 8767 | keep |
| `code-auth` | Credential storage for the hoocode coding agent: auth.json API keys and OAuth tokens with locked refresh | 4 | 879 / 994 | keep |
| `code-browser` | The built-in browser of the hoocode coding agent: one shared Chromium per session, one tab lease per agent, driven through the external agent-browser program | 1 | 6319 / 2567 | keep |
| `code-capabilities` | Capability index for the hoocode coding agent: BM25 search over loaded skills, subagents and plugins (DocSearch) | 0 | 577 / 0 | keep |
| `code-cli` | CLI argument parsing and mode dispatch for the hoocode coding agent | 1 | 13832 / 297 | keep |
| `code-main` | Main entry point for the hoocode coding agent | 0 | 11 / 4970 | the `hoocode` binary |
| `code-mcp` | MCP server discovery and folder/plugin trust for the hoocode coding agent: mcp.json sources, precedence, trust store and /mcp states (no MCP client here) | 3 | 2031 / 0 | keep |
| `code-media` | Image handling for the hoocode coding agent: format sniffing, resize/re-encode for model input | 4 | 1779 / 608 | keep |
| `code-models` | Model registry for the hoocode coding agent: built-in catalog plus models.json custom providers and overrides | 5 | 2299 / 1362 | keep |
| `code-modes` | Modes for the hoocode coding agent: ask/plan/build/debug prompts, hoo-config.json, /mode /plan /grill /goal /approve | 4 | 1190 / 1107 | keep |
| `code-native` | Tier C native plugin helpers for the hoocode coding agent: the per-session supervisor that downloads, starts, watches and restarts one helper process per plugin | 1 | 2387 / 1669 | keep |
| `code-paths` | App identity, config directories and path helpers for the hoocode coding agent | 20 | 1145 / 475 | keep |
| `code-permissions` | Permission gate for the hoocode coding agent: per-mode tool policy from hoo-config.json and approval prompts | 4 | 3250 / 2371 | keep |
| `code-plugins` | Plugins for the hoocode coding agent: loading Agent Plugins 1.0 and Claude plugin layouts (discovery, precedence, folder trust, and the skills and MCP servers they contribute), and installing them from git marketplaces | 5 | 5295 / 2783 | keep |
| `code-prompts` | Prompt templates for the hoocode coding agent | 2 | 794 / 0 | keep |
| `code-resources` | Resources for the hoocode coding agent: skills, prompt templates, slash commands, agent definitions, context files | 7 | 4503 / 3166 | keep |
| `code-rpc` | RPC mode for the hoocode coding agent | 2 | 1586 / 1056 | keep |
| `code-scheduler` | Cron scheduler for the hoocode coding agent: the CronCreate, CronList and CronDelete tools and the store that fires due prompts | 2 | 2917 / 0 | keep |
| `code-session` | Session handling for the hoocode coding agent | 6 | 2527 / 1121 | keep |
| `code-settings` | Global and project settings.json for the hoocode coding agent | 9 | 2473 / 1955 | keep |
| `code-subagents` | Subagent orchestration for the hoocode coding agent | 3 | 14402 / 13307 | keep |
| `code-task-store` | In-process task store for the hoocode coding agent (TodoWrite plan items, subagent runs) | 9 | 1474 / 0 | keep |
| `code-tool-api` | Shared tool plumbing for the hoocode coding agent: tool definitions, output truncation, path resolution | 13 | 1157 / 125 | keep |
| `code-tool-bash` | The Shell tool for the hoocode coding agent: shell resolution, process-tree kill, streamed and truncated output, background jobs (ShellOutput, ShellKill) | 5 | 3230 / 1911 | keep |
| `code-tool-image` | The Image and Video tools for the hoocode coding agent: makes images and short videos in the background | 2 | 4515 / 2703 | keep |
| `code-tool-web` | The WebFetch and WebSearch tools for the hoocode coding agent: read a page, search the web | 1 | 1044 / 284 | keep |
| `code-tools` | Coding tools for the hoocode coding agent | 4 | 1255 / 0 | keep |
| `code-tools-fs` | File tools for the hoocode coding agent: read (with read-dedup) | 4 | 3628 / 2861 | keep |
| `code-tools-optin` | Opt-in tools for the hoocode coding agent: TodoWrite, AskUserQuestion and the plugin tools | 4 | 975 / 1140 | keep |
| `code-update` | Startup version check and self-update (`hoocode update`, `/update`) for the hoocode coding agent | 2 | 2207 / 0 | keep |
| `code-wasm` | WASM extension host for the hoocode coding agent: runs internal-tier plugin components (hoocode:extension@0.1.0) in wasmtime with per-call instances, limits and a gated wasi:http | 1 | 2810 / 742 | keep |

### Coding agent UI (`code-tui-*`)

| Crate | Does | Used by | src / tests lines | Status |
|---|---|---|---|---|
| `code-tui-app` | The coding agent's interactive mode on the hoocode TUI | 1 | 32999 / 8765 | keep |
| `code-tui-keybindings` | The coding agent's keyboard map: app keybindings, keybindings.json loading and hint text | 4 | 2134 / 2407 | keep |
| `code-tui-selectors` | The coding agent's pickers and dialogs on the hoocode TUI | 1 | 9484 / 6443 | keep |
| `code-tui-theme` | Color themes for the hoocode coding agent's interactive mode | 6 | 3042 / 3383 | keep |
| `code-tui-widgets` | The coding agent's chat transcript widgets on the hoocode TUI | 2 | 16050 / 11345 | keep |

### TUI library (`tui-*`)

| Crate | Does | Used by | src / tests lines | Status |
|---|---|---|---|---|
| `tui-components` | UI components for the hoocode TUI | 4 | 11155 / 7873 | keep |
| `tui-fuzzy` | Fuzzy matching for the hoocode TUI | 4 | 365 / 0 | keep |
| `tui-glyphs` | The TUI status glyphs and their animation frames: one set for every surface | 3 | 159 / 0 | keep |
| `tui-highlight` | Syntax highlighting for the hoocode TUI, using the highlight.js 10.7.3 engine and grammars | 1 | 2327 / 291 | keep |
| `tui-images` | Terminal image rendering for the hoocode TUI | 4 | 1070 / 382 | keep |
| `tui-keys` | Keyboard handling for the hoocode TUI | 8 | 2456 / 936 | keep |
| `tui-ratatui` | Generic ratatui adapter for the hoocode TUI: renders ratatui widgets into the line-based Component model (line helpers, palette, RatatuiComponent) | 3 | 1386 / 172 | keep |
| `tui-render` | Differential rendering for the hoocode TUI | 7 | 5085 / 3101 | keep |
| `tui-terminal` | Terminal abstraction for the hoocode TUI | 3 | 3340 / 343 | keep |
| `tui-util` | Shared utilities for the hoocode TUI | 14 | 2499 / 685 | keep |

### Other

| Crate | Does | Used by | src / tests lines | Status |
|---|---|---|---|---|
| `models-sync` | Regenerates the model catalog data from models.dev (the models-sync tool) | 0 | 1102 / 507 | keep |

<!-- END generated -->

## Deleted 2026-10-08

Ten crates were removed, as agreed in
the 2026-10-08 crate decision. Azure was dropped
later the same day (65 crates), so `ai-provider-azure` is listed below too.

| Crate | Why | What moved or is left |
|---|---|---|
| 5 umbrellas: `hoocode`, `agent`, `ai`, `code`, `tui` | Only for crates.io, which is dropped | `ai`'s tests moved to `ai-registry` (below); `ai`'s `oauth_providers` test was dropped, as it only tested the umbrella's own install wrapper |
| `agent-mcp` | **Kept 2026-10-14, not deleted.** It is the home of the MCP client that [agent.md](../design/agent.md) builds on rmcp | See [README.md](../design/README.md) Engineering decisions |
| `agent-orchestrator`, `agent-tools` | hoocode SDK ports the product never calls; `code-agent-session` does the job | Nothing |
| `ai-images` | No tool or command generates images | Not done: `ai-models` `catalog::IMAGE_MODELS_JSON` and `data/image-models.json` still exist and are maintained by hand (models.dev lists no image models). A follow-up. |
| `code-extensions` | Unused WASM host; costs ~55 s per clean build | `build-speed.md` D5 no longer applies |

**Moved to `ai-registry`** (`crates/hoocode-ai-registry/tests/it/`): `cache_retention`,
`cross_provider_handoff`, `github_copilot`, `live_matrix`, `routing`, `stream_hooks`, with
their `tests/data/red-circle.png`. Imports now name the leaf crates directly.

**Azure removed (`ai-provider-azure`, 65 crates).** The decision said "Not used", and the
provider was wired into `ai-registry` only, so it was deleted with its `azure-openai-responses`
API, the `AZURE_OPENAI_*` env vars, the `/login` display name, the help text and the 47
`azure-openai-responses` entries in `ai-models` (`catalog`). `ai-provider-openai-responses` keeps
the shared Responses plumbing; only its doc comments mentioned Azure. The catalog now has
1182 entries at the time. The models.dev sync (`hoocode-models-sync`) filters the Azure
provider out (`DROPPED_PROVIDERS`), so a regeneration does not bring it back. Its
`data/overrides.json` adds `claude-haiku-5-5` (anthropic) when models.dev lacks it.

## Upkeep

Refresh the tables with:

```bash
python3 scripts/maps/packages.py          # rewrite the generated tables
python3 scripts/maps/packages.py --check  # exit 1 with a diff if the page is stale
```

The generator reads `cargo metadata` and writes only the part between the markers:
"Does" from each crate's `Cargo.toml` `description`, "Used by" and the line counts
from the tree, and Status kept by name. A new crate gets Status `keep`; set it by
hand. `--check` runs in CI after the rename (step 0c). Keep crate descriptions
accurate, since they are the "Does" column.
