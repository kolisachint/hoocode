# Agent

Status (2027-01-01): Built: agent tools, scoped models, scheduler and `/loop`, extras (version check, chime), DocSearch, MCP client, plugins (see plugins.md), app-server and rpc approvals. Web and browser tools are built in, off by default (2027-01-01, plugins.md Built-in web and browser). Partly built: MCP schema deferral (setting read by nothing). Tool names follow option D (2026-11-19, plugins.md PL-17). Built in P2: origin, names, selectors in `--tools`. Built in P2b (2026-11-19): selectors in permission rules, the gate and the approval relays read the origin, malformed selectors refused. Open: P4 (TUI). Open items are at the end.

## Principles

- **Standards first.** MCP, Agent Skills, Agent Plugins 1.0, the Claude plugin and marketplace layouts (read only), and the Codex app-server wire format. A vendor format only where no standard covers it. Plugins: plugins.md.
- **MIT only.** Copy nothing from `../codex` (Apache-2.0): no code, schemas or generated types. Running it in tests is fine.
- **No always-on token cost.** Optional tools stay off until a flag or setting turns them on. Every tool schema is sent on every request.
- **Fail closed.** A gated tool does not run without asking. In a headless run with nobody to answer, it is denied unless `auto_allow` lists it.
- **Trust before start.** Only trusted MCP servers start. Trust binds to the approved command, args or URL. A change shows a diff and asks again. Trust records live outside the repo.
- **Subagents never get** plugin-management tools or Cron tools. Their names are passed in `--disallowed-tools` on both spawn paths. Cron tools are not registered outside an interactive run. Plugin-provided tools: see plugins.md.
- **Schedules fire only in an open interactive session.** No headless daemon: nobody is there to approve tools.
- **Tool names are final.** One rule (2027-01-02): a tool that ships with hoocode is PascalCase and says what it does (`WebFetch`, `BrowserOpen`); an MCP tool is `mcp__<server>__<tool>` for the model and `<tool> mcp:<server>` for a person. No aliases and no old names, except names a release had: the browser tools' `browser_*` names still match in rules, modes, agents, `--tools` and calls (`current_tool_name`): `ext_*` and `mcp_*` are removed, not aliased (2026-11-19). Identity is structured (origin); the model-facing name is for the model only (plugins.md Naming and identity). The Tools pane sort keys use old TS names, but only for sorting.
- **Config and env names** are `hoocode` and `HOOCODE_` only. Writes go to a temp file, then rename.

Numbers a contributor needs:

| Item | Value | Source |
|---|---|---|
| MCP request deadline | 60 s | `hoocode-agent-mcp/src/client.rs` |
| MCP reconnect after a drop | once | `client.rs` |
| Scheduler tick | 30 s, idle only | `hoocode-code-scheduler/src/lib.rs` `TICK_INTERVAL` |
| Late-fire window | 10 min | `store.rs` `LATE_FIRE_MINUTES` |
| Turn chime | turn over 10 s; repeats within 5 s dropped | `hoocode-code-tui-app/src/chime.rs` |
| Version check | once a day | `hoocode-code-update` |
| `/loop auto` default | 10 turns | `auto_loop.rs` |

## How it works

### Tools

| Tool | Registered in | Default | Notes |
|---|---|---|---|
| `Read`, `Shell`, `Edit`, `Write` | `hoocode-code-tools-fs`, `hoocode-code-tool-bash` | on | Core four. The last core tool cannot be turned off. |
| `WebFetch`, `WebSearch` | `hoocode-code-tool-web` | off (`enableWeb`, user settings) | See plugins.md Built-in web and browser. |
| `BrowserOpen`, `BrowserSnapshot`, `BrowserAct`, `BrowserScreenshot`, `BrowserTabs`, `BrowserWait`, `BrowserNav`, `BrowserEval` | `hoocode-code-browser` | off (`enableBrowser`, user settings) | macOS and Linux. |
| `AskUserQuestion` | `hoocode-code-tools-optin` `ask_options.rs` | on | Dialog host is the TUI, or `NoUi` outside it. |
| `CronCreate`, `CronList`, `CronDelete` | `hoocode-code-scheduler` | on, interactive only | Never in print, json, rpc or subagent runs. |
| `Agent`, `AgentOutput` | `hoocode-code-subagents` | on | `Agent` starts a subagent. `AgentOutput` reads its result. |
| `ShellOutput`, `ShellKill` | `hoocode-code-tool-bash` `job_tools.rs` | on when `enableBackgroundShell` (default true) and interactive | Background shell jobs. |
| `TodoWrite` | `hoocode-code-tools-optin` `todo.rs` | on (`enableTodoWrite`, default true) | Main session only. |
| `Image`, `Video` | `hoocode-code-tool-image` | on (`enableImage`, `enableVideo`) when a login can make one | Build mode only. Background. Every mode and subagents, except `--light`, warm workers and detached runs. Each one asks. See Image tool. |
| `SearchPlugins`, `ListPlugins`, `InstallPlugin`, `UninstallPlugin`, `ProposePlugin` | `hoocode-code-tools-optin` `plugins.rs` | off (`enablePluginTools`) | Main session only. Takes effect at the next session. |
| Plugin and MCP tools | `hoocode-code-wasm` (WASM, name as the plugin declares it); `hoocode-code-mcp` and `hoocode-agent-mcp` (MCP, `mcp__<server>__<tool>`) | per plugin or server | See plugins.md Naming and identity and MCP client. |

- Default active list (`DEFAULT_ACTIVE_TOOL_NAMES`, `hoocode-code-agent-session/src/session.rs`): `Read`, `Shell`, `Edit`, `Write`, `AskUserQuestion`, `CronCreate`, `CronList`, `CronDelete`, `DocSearch`.
### Image tool

`Image` creates a picture, or edits one, with the model tagged `image` in `scopedModels`. Its
parts: `hoocode-code-tool-image` (schema, preflight, manager, files, request, errors), the gate in
`hoocode-code-permissions` (`GATED_TOOLS`, `describe_image`, the session-only Always), the setting
`enableImage` and the tag in `hoocode-code-settings`, `pick_image_model` in `hoocode-code-models`,
the `i` tag in the scoped models picker and the Image row in the Tools pane of `/settings`, and the rows in the
task panel's Agents tab (`TaskSource::Image`, `RowAction::Abort`).

Flow of one call:

1. Schema validation. `prepare_arguments` runs first, so a wrong `action`, `aspect_ratio` or
   `size` gets the friendly text from preflight, not a validator message.
2. Preflight (`ToolDefinition::preflight`, `PreflightFn` in `hoocode-agent-types`). It runs after
   validation and before the gate. It checks every parameter and collects all problems, each with
   its fix; `Err` refuses the call and nobody is asked. It resolves the model now and returns the
   canonical arguments: `action`, `prompt`, `model` (`provider/id`), `source_image` (absolute, edit
   only) and `aspect_ratio` when given. An edit with no `aspect_ratio` gets the one closest to its
   source (log scale, EXIF orientation applied) on a model with `sizes: true`, with
   `aspect_ratio_from: "source"`, shown as `(closest to the source)`. `size`
   (`1K`, `2K`, `4K`) is there when given; one the model does not make is refused. The gate shows
   these, the placeholder sees them and execute runs them, so what the user approves is what runs. `preflight` is a generic hook: any tool may
   check and complete its call this way.
3. Gate. One rule: Image always asks, even with `skip_permissions`, unless the mode's `auto_allow`
   names it. Always lasts for this session and this mode, in memory, and is never written to
   `hoo-config.json`. Plan mode and modes that deny Write or Edit block it before any allow. In the
   app-server the approval policy and sandbox decide it too (see the approval policies below).
4. Placeholder. Reserves the id (`img-N`, never reused in the session) and the row, and says where
   the file will be saved.
5. Background execute. The run blocks until the file is saved or has failed. At most `MAX_RUNNING`
   (2) run at once; a third call is refused, not queued. One request, no retry, no fallback model.
   The model is read fresh and must still be the one the gate showed, or the run fails and asks for a
   new approval.
6. File and message. The file is `<session file without extension>/images/img-N.<ext>` (a per-process
   temp folder without a session file). Its real type sets the extension. The result text gives the id,
   the path, the real size and the model, and says so when the picture is more than 10% off the
   asked ratio, or, for an edit that asked for none, off the source's shape. The loop pushes it as a background result, like a finished
   `Agent` or shell job. The model gets the path, never the pixels; the message tells it to look once with `Read` before it reports.

Why there is no `ImageOutput` tool: the file is the output, and `Read` already shows an image. A second
tool would add a call and a place to show the pixels twice.

Why no retry and no fallback: a retry or a second model is a second charge the user did not ask for,
and a different model makes a different picture from the one they chose. A failure says why (quota,
login, policy, rejected, no image, timeout, dropped, cancelled, provider error) and ends with `Not retried.`.
An image call can fail inside a response that completes: the Responses provider keeps its status and error
in the message's `diagnostics`, and `no_image` (`errors.rs`) reads them. With no reason from the provider the
text says so and tells the model not to guess; a refusal tells it not to reword the prompt to get around it.
After a quota or rate-limit failure, preflight refuses the next call for that model and size for 45 s (the
provider health time), with the provider's message and the seconds left, so nobody approves a call that
will fail. Another size or model is not held back: Agnes refused 4K and made 2K seconds later. An image of that
model and size that works clears it. The record is `provider_health` under `image:<provider>/<model>:<size>`; the
tool reaches it through the `ImageHealth` trait, wired in `hoocode-code-cli` `runtime.rs`.
The result's `details` hold `seconds` and the provider's `usage` when it reports one. Session totals count
assistant messages only, so image usage is not in them, as subagent usage is not.

Verified models: `crates/hoocode-ai-models/data/image-models.json`. A row, or a `true` flag, is added
only after `scripts/live/check_image_models.py --spend` passes for it (see `docs/design/README.md`).
The script sends 1K only; Agnes 2K and 4K creates were checked by hand on 2026-12-25 (4K took 31 s).
`edit` says the model takes a source image. `sizes` says it takes the aspect ratio as a size.
`resolutions` lists the values of `size` it makes (only `1K` when absent). An image may be up to
64 MB, as a reply, a download or a source; a source is scaled to 2000 px and 4.5 MB of base64 (or
the row's `maxSource`) before it is sent, so an edit of a 4K image starts from a smaller copy. The
task panel row shows `image`, the prompt, the model's short name, the run clock while it runs, and
then `done`, the failure reason, or `cancelled`. `x` twice stops a running one.

- Tool lookup has no alias table. The old TS names (`Task`, `TaskOutput`, `SearchCodebase`, `SearchHooCode`, `bash`) appear only in `tool_row_sort_key` (`settings_selector.rs`), which sets row order in the Tools pane.
- Plugin tool permissions (`hoocode-code-tools` `permissions.rs`): `SearchPlugins` and `ListPlugins` are read-only. `InstallPlugin` is granted with no prompt and refuses an untrusted marketplace. `UninstallPlugin` and `ProposePlugin` prompt. An unknown tool name is denied, so each new name needs a class.

### Video tool

`Video` (`hoocode-code-tool-image` `video/`) makes short videos: text-to-video and
image-to-video, Magic Hour `ltx-2.5` first. A video is a job, not a stream: a free estimate,
one create call, polls by id, a download without the key (`hoocode-ai-provider-openai`
`videos/`, job types in `hoocode-ai-types`). The record `videos/vid-N.json` (0600) is written
before the create and holds no key or URL. `action: "resume"` fetches a charged job by id.
Off until `enableVideo`; the model is the `scopedModels` entry with `"video": "only"` (`v` in
`/model`). Verified values are in `ai-models` `data/video-models.json`
(`scripts/live/check_video_models.py`). Default 5 s, cap 10 s, 480p, 16:9, no sound, one at a
time. Not in print, json, light or subagent runs.

### Models and scoped models

Settings key `scopedModels` in `~/.hoocode/settings.json` (or the project file). It is an ordered list:

```json
{ "model": "provider/id", "effort": "high", "category": "cheap", "alias": "short-name" }
```

- `effort` and `category` are optional. `category` is the kind of work: `cheap` or `fast` is look-ups, `standard` is building, `capable` is hard problems. `/model` writes `fast`, `standard` and `capable`.
- `alias` is unique across the list and uses only `[a-z0-9-]`. It cannot be a category name or a glob.
- A project `scopedModels` replaces the global list. It never merges. `scopedModels: []` is an empty list, which is present.
- The old keys `enabledModels` and `modelCategories` are not read. There is no migration.

| Rule | Behaviour |
|---|---|
| Name match | Alias (exact), then exact id, then a unique substring of the id. Several matches is an error that lists the candidates. |
| Hard limit | Agents use only the models the person chose. With none chosen they run on the main chat's model, at every depth (`HOOCODE_SUBAGENT_TIER_BASE`). Nothing is picked by price. An agent file's own `model:` id stands while nothing is chosen. |
| Kinds of work | `look-up` (reading and searching), `build` (edits, tests, commands), `hard` (design, reviews, after 2 failed tries). Each built-in agent names its own in `model:`. The old category names still work there. |
| A kind with no model | The main chat's model. |
| Several entries for one kind | The first in the list. |
| Main model | Never has a kind. |
| The model's own choice | It may name a kind of work, never a model. It does so in two cases only: the same task has failed twice (`hard`), or the task is another kind of work than the agent's usual one. The rule stands once in the system prompt (`## Models`), in the Agent tool's `model` text and in the task agent's prompt. A name that is not a kind is not used, and the result says which model ran. |
| Effort | A scoped effort is clamped to the nearest level the model supports. |
| Main model | Never gets categories. Categories choose subagent models only. |
| `--models` | Session-only override of the scope, as `id:effort`. Not written to disk. Passed on to nested subagents. |

- Agent tool params: `model` (a kind of work) and `effort` (overrides the chosen effort). `complexity` is removed. Each result starts with `[model: ...]`.
- `/model` keys: `enter` change, `e` effort, `x` back to the main chat's model. `ctrl+x m` cycles the saved models, each once, with its saved effort.
- `scripts/live/check_model_choice.py` runs twelve kinds of work against a live model and checks which agent and which model each one got. It makes no picture and no video. It is a dry run without `--spend`.
- Effort names accepted over app-server: `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`.

### Scheduler and `/loop`

- Store: `<cwd>/.agents/scheduled_tasks.json`, with a lock file. Fields include `ownerPid`, `ownerSessionId` (display only) and `fireCount`. Both owner fields are optional, so old files load.
- Cron: 5 fields, local time. `1-7` is Monday to Sunday. No seconds, `L`, `#` or nicknames.
- Ticks run every 30 s, only while the agent is idle (`Mode::agent_busy()` is false).
- A fire is claimed under the file lock. A task fires once per due minute. The store records the due minute. A task is never due before its creation minute.
- Ownership: a claim fires a task only for its owner pid. If the owner pid is dead (`kill(pid, 0)`), the claimer adopts the task and the TUI warns. Ownerless tasks are never adopted. On non-unix, an owner is assumed alive.
- Late fire: a due prompt runs at the next idle tick within 10 minutes. After that it is skipped with a warning. One-shot tasks are removed either way.
- Fire message: `⏰ Scheduled task <id> (<cron>, recurring|once)`, then the prompt. A prompt that starts with `/` is sent unchanged, with a status line instead of the message.

| Form | Meaning |
|---|---|
| `/loop "<cron>" <prompt>` | Recurring cron task. |
| `/loop <N>m\|<N>h\|<N>d <prompt>` | Becomes `*/N * * * *`, `0 */N * * *` or `0 0 */N * *`. Minutes and hours must divide evenly. |
| `/loop once <schedule> <prompt>` | One-shot. |
| `/loop list`, `/loop delete <id>`, `/loop stop` | Manage. `stop` ends `/loop auto` and this session's `/loop` prompts. |
| `/loop auto [--max-turns N] <task>` | Re-prompts after each turn. Ends on `LOOP_DONE`, the cap, an abort or an error. Yields while the agent works, while messages are queued or while the editor has text. `AskUserQuestion` takes the recommended option, or stops the loop if there is none. |

- Print, rpc and subagent processes never tick.
- The tick uses the session's current cwd. The tools use the cwd the session started with. `/cd` makes them differ (AG-15).

### Extras

| Feature | Rule | Setting or switch |
|---|---|---|
| Version check | Once a day. Never in print, json or rpc. Asks npm for `@kolisachint/hoocode`. State in `~/.hoocode/version-check.json`. Never replaces the binary by itself; `hoocode update` and `/update` install on request. | `checkForUpdates` (default true), `HOOCODE_OFFLINE=1`, `--offline` |
| Update command | `hoocode update` and `/update` install it (`--check` only reports). Curl and direct installs swap the checked release archive over the real binary (links resolved, so a run through `hoo` on macOS updates `hoocode`; the new binary must report the new version before the swap; Windows moves the running file aside first); inside `node_modules` it is npm or bun, under the package that was installed (`hoocode` or `@kolisachint/hoocode`); the pip cache goes through the launcher's own Python, or `pipx upgrade` / `uv tool upgrade` for those envs. Package managers run with stdin closed and stop after 10 minutes. `/update` then restarts into the release when the session is idle (no turn, `!` command, background job or subagent, empty editor): the loop exits as for a fatal error, the ordered shutdown flushes and releases the session and restores the terminal, and `main` execs the new program (the swapped binary, or the first `hoocode` on `PATH` after a package manager, only if it reports the new version) with the original flags minus the run's message and session choice, plus `--session <file>`. A failed exec prints how to reopen the session. No restart on Windows, or for an unsaved session that has messages. | none |
| Completion chime | One terminal bell for a turn over 10 s, not on abort. Right away for an `AskUserQuestion` question. Not for MCP elicitation. | `terminal.chimeOnTurnComplete` (default **false**) |
| Install telemetry | Sends nothing. The key is accepted and kept. | `enableInstallTelemetry` (default true) |
| OpenRouter attribution | Env switch. | `HOOCODE_TELEMETRY` |

### Web tools

- `WebFetch` and `WebSearch` are built in and off by default (plugins.md Built-in web and browser, 2027-01-01).
- The permission gate also names a plugin's network calls `WebFetch` (`hoocode-code-permissions`). There it is a permission category, not the tool. The TUI picks a renderer from the plugin's hint (`web-fetch`, `web-search`), not from the name (tui.md External tools); the built-in tools draw by their own names.

### DocSearch and capability index

- Tool `DocSearch`: params `query` (required) and `limit` (optional).
- Searches live capabilities only: kinds `subagent`, `plugin`, `skill`. Not docs (AG-19).
- Index: crate `hoocode-code-capabilities`. BM25 with camelCase and snake_case splitting. In-process, no dependencies.
- Code search is `rg` in Shell. `CodeSearch` and the semantic index setting were removed on 2027-01-01; `--enable-semantic-index` is still accepted and says it is not available.

### Extensions

- Extensions are MCP servers, Agent Skills, subagents, and WASM components shipped in plugins. Plugins: plugins.md.
- Skills: `SKILL.md` frontmatter follows the Agent Skills rules. Problems are warnings. Plugin skills are named `<plugin>:<skill>`.
- `allowed-tools` in a plugin skill is parsed, then dropped with a warning that it is ignored. hoocode never honours it, and records no approval (PL-5, 2026-11-18).
- Overloaded word: "extension" also names mode extensions and UI requests (`hoocode-code-modes/src/extension.rs`).

### MCP client

- Library: rmcp. `Cargo.lock` has 3.6.0; `hoocode-agent-mcp/Cargo.toml` requires 3.5.1. Only `hoocode-agent-mcp` depends on rmcp (`migration/dep-firewall.json`).
- Crates: `hoocode-agent-mcp` (client, transports, OAuth) and `hoocode-code-mcp` (config discovery, trust, expansion).
- Transports: stdio and Streamable HTTP. Legacy HTTP+SSE is dropped.
- Config files, in precedence order:

| File | Scope | Trust |
|---|---|---|
| `~/.agents/mcp.json` | user | trusted |
| `./.agents/mcp.json` | project | folder grant, re-asked on change |
| plugin `mcp.json` | plugin | trusted once the plugin loads (user plugins), or after folder grant (project plugins) |

- Server fields: `command`, `args`, `env`, `url`, `headers`. `${VAR}` and `${VAR:-default}` expand at connect time in all of them except the names. An unset variable with no default fails that server. The diagnostic names the variable, never its value. The trust fingerprint hashes the text as written.
- Trust store: `mcp-trust.json` in the agent dir (`hoocode_code_paths::agent_dir()`). Shared with plugins. Outside the repo.
- Tool names: `mcp__<server>__<tool>` (plugins.md Naming and identity). A name that is too long keeps 55 characters, then `_` and 8 hex FNV-1a digits (`naming.rs`). Built in P2 (2026-11-19).
- Runtime: 60 s request deadline. One reconnect after a drop. Tool progress shows in the TUI. Aborting a turn cancels the call. Tool-list changes apply at the next turn (not verified, AG-11).
- Elicitation: asked in the TUI. Print and rpc decline it (AG-11).
- `/mcp` lists servers with state: connected, not trusted, auth needed, failed.
- OAuth: PKCE, metadata discovery, `iss` check. Client identity is the Client ID Metadata Document `https://kolisachint.github.io/hoocode/oauth-client.json` (constant `CLIENT_METADATA_URL` in `oauth.rs`). Dynamic registration is the fallback. The JSON file is not in this repo (AG-9).
- Token files: `<data dir>/mcp-auth/`, one per issuer, owner-only (0600 in a 0700 directory). Each file records its issuer, which is checked on load.
- A server with its own `Authorization` header connects with that header only. No OAuth, no stored tokens.
- Spec version: the old target `2026-07-28` is not pinned in our code. rmcp negotiates it (AG-10).
- Subagents get MCP tools only when their tool list names them (a selector such as `mcp:<s>` or `mcp:*`) or inherits all tools.

### Subscription logins: client identity and OAuth state

Logins for Claude (`anthropic`), ChatGPT (`openai-codex`) and Gemini (`google-gemini-cli`, with Antigravity) send a pinned client identity. These are source constants:

| Constant or header | File | Value | Sent as |
|---|---|---|---|
| `CLAUDE_CODE_VERSION` | `crates/hoocode-ai-provider-anthropic/src/request.rs:20` | `2.1.354` | `user-agent: claude-cli/<version>` on OAuth requests |
| `DEFAULT_ANTIGRAVITY_VERSION` | `crates/hoocode-ai-provider-google-gemini-cli/src/lib.rs:41` | `2.38.0` | Antigravity `User-Agent`. Env `HOOCODE_ANTIGRAVITY_VERSION` overrides it (existing, not added) |
| Gemini CLI headers | `crates/hoocode-ai-provider-google-gemini-cli/src/lib.rs` (`provider_headers`) | `google-cloud-sdk vscode_cloudshelleditor/0.1`, `gl-node/22.17.0` | `User-Agent`, `X-Goog-Api-Client` |
| Google OAuth `User-Agent` | `crates/hoocode-ai-oauth-google/src/gemini_cli.rs:104`, `antigravity.rs:145` | `google-api-nodejs-client/9.15.1` | token and login requests |
| `CODEX_ORIGINATOR` | `crates/hoocode-ai-provider-openai-codex/src/lib.rs:62` | `pi` | `originator` header and the `user-agent` prefix |
| `DEFAULT_ORIGINATOR` | `crates/hoocode-ai-oauth-openai-codex/src/lib.rs:25` | `pi` | `originator` in the authorize URL. Must equal `CODEX_ORIGINATOR` |

Not one of the three, same rule: `crates/hoocode-ai-oauth-github-copilot/src/lib.rs:13,17-19` (`GitHubCopilotChat/0.35.0`, `vscode/1.107.0`, `copilot-chat/0.35.0`).

Refresh: `grep -rn "CLAUDE_CODE_VERSION\|DEFAULT_ANTIGRAVITY_VERSION\|CODEX_ORIGINATOR\|DEFAULT_ORIGINATOR\|google-api-nodejs-client\|gl-node\|vscode_cloudshelleditor\|GitHubCopilotChat" crates`. The list above is the whole set.

OAuth `state`, as built:

| Provider | `state` sent | Callback check | Pasted input check |
|---|---|---|---|
| Anthropic | the PKCE verifier (`crates/hoocode-ai-oauth-anthropic/src/lib.rs:51`) | the callback server rejects a mismatch before it takes the code (`crates/hoocode-ai-oauth/src/callback.rs:219`, `CodeAndState`) | `parse_pasted` rejects a mismatch (`lib.rs:196`). A bare code with no `state` is accepted and the verifier is used |
| Google | the PKCE verifier (`crates/hoocode-ai-oauth-google/src/lib.rs:142`) | the flow compares to the verifier and fails with `OAuth state mismatch - possible CSRF attack` (`lib.rs:221`, `CodeAndStateDeferred`) | the same check (`lib.rs:235-236`). A pasted URL with no `state` is accepted |
| ChatGPT | a random UUID, not the verifier (`crates/hoocode-ai-oauth-openai-codex/src/lib.rs:37`, `:251`) | the callback server rejects a mismatch, then requires the code (`callback.rs:171`, `StateThenCode`) | `parse_pasted` rejects a mismatch when one is present (`lib.rs:219`). A bare code is accepted |

All three compare the returned `state` to the one they sent. A pasted bare code skips the comparison; that is the user's own paste.

### Plugins

Moved to [plugins.md](plugins.md): formats, locations, install and trust, model tools, the two extension tiers.

### App-server and rpc

App-server (`hoocode app-server`):

- Crates: `hoocode-app-server-protocol` (serde types, no I/O), `hoocode-app-server` (connections, threads, approvals, transports). The server does not depend on `hoocode-code-cli`. The CLI passes a `SessionFactory` trait object.
- Listen: `--listen stdio://` (default), `unix://` (default path) or `unix://PATH`.
- Default socket `<agent dir>/app-server-control/app-server-control.sock`. Directory 0700, socket 0600. If the path answers, refuse with "already running". Otherwise remove the stale file and bind.
- Framing: stdio is one JSON object per LF line. Unix socket is one JSON object per WebSocket text frame.
- Wire: no `"jsonrpc"` field (accepted if sent). Request `{id, method, params?}`. Response `{id, result}` or `{id, error:{code,message,data?}}`. Notification `{method, params?}`. Server-to-client request ids are integers from one counter.
- A connection must send `initialize` first, or get `-32600`. Requests on one connection run in order. Connections run in parallel. Turns run in the background.

| Method | Notes |
|---|---|
| `initialize` | Result: `userAgent`, `codexHome`, `platformFamily`, `platformOs`. `capabilities.requestUserInput: true` says the client answers questions (below). |
| `thread/start` | New session in the server cwd. Optional `model`, `effort`, `dynamicTools`, `approvalPolicy`, `sandbox`, `developerInstructions` (added to the system prompt; subagents do not get them). Caller subscribes. |
| `thread/resume` | By `threadId` or `path`. Rebuilds turns. Replays pending server requests to the caller. Optional `dynamicTools` replaces the thread's client tools between turns; `approvalPolicy`, `sandbox` and `developerInstructions` change between turns (a thread opened from disk has no instructions until a resume gives them). |
| `thread/list`, `thread/read`, `thread/unsubscribe` | Newest first, `limit` and `cursor`. `read` does not subscribe. |
| `turn/start` | `input` (text, data-URL or local image). Optional `model` and `effort`. Error if a turn is running. |
| `turn/steer`, `turn/interrupt` | Steer needs `expectedTurnId`. Interrupt denies pending approvals and answers `{}` at once. |
| Neutral stubs | `account/read`, `model/list`, `configRequirements/read`, `skills/list` (empty), `thread/loaded/list`. |

Approvals:

| hoocode tool | Server request | Item |
|---|---|---|
| `Shell` | `item/commandExecution/requestApproval` | `commandExecution` |
| `Edit`, `Write` | `item/fileChange/requestApproval` | `fileChange` |
| `WebFetch`, `WebSearch` | `item/commandExecution/requestApproval` | `dynamicToolCall` |

Gates read the origin, not the name: a plugin tool with one of these names is not gated (2026-11-19, P2b). The `WebFetch` category is the built-in network permission, which a plugin's network request is asked as, once per site.

- Decisions: `accept` runs once. `acceptForSession` runs and skips re-asking that tool on this thread, in memory only. `decline` denies. `cancel` denies and interrupts. Anything else counts as `accept` for that call. "Always" (global config write) is never offered.
- Policy is `hoocode-code-permissions` `evaluate` with "has UI" set true.
- First answer wins. Every subscriber gets `serverRequest/resolved`. Late answers are ignored.
- Interrupt, unload and shutdown deny every pending approval. A dropped connection does not deny. The request stays pending and is replayed to the next subscriber on `thread/resume`.
- The gate runs `block_in_place`, so the runtime must be multi-thread.
- `acceptForSession` also answers the thread's other open requests that it covers (same tool, other subagents mostly). Each one gets its `serverRequest/resolved`.
- A request for a browser tool carries `page` (ours): the address the calling agent's tab was last seen at, from the helper's own answers. Absent when unknown.

Subagents (2027-01-02):

- A subagent's gated call is decided by the thread that started its tree, at any depth: same mode, `approvalPolicy`, `sandbox`, session grants and clients as the thread's own calls. `AppServer::clearance_relay` is the pool's `ClearanceRelay`. The request names the session file, so threads in one process do not mix. A session with no loaded thread denies with the reason.
- What a child's own rules let run can still be the thread's to decide (`untrusted`, `read-only`), so an app-server process sets `HOOCODE_INTERNAL_APPROVALS_CONFIRM_ALL` for its children: they send those calls up too, marked `check`, and mostly get an answer with nobody asked.
- The server request is the same as for the thread's own call, plus `subagent: {id, name, path, task, depth}` (ours; absent for the thread's own). `path` is every agent type from the top one to the one that asks. `itemId` is the thread's own `Agent` call above them all, since that is the item a client has.
- `decline` answers that call only: the subagent goes on. `cancel` interrupts the whole turn. A subagent that ends, or a Stop, takes its open request back (`serverRequest/resolved`).
- `turn/subagents/updated` (ours): `{threadId, turnId, subagents: [{id, parentId, itemId, name, task, depth, state, activity, model, startedAtMs, endedAtMs}]}`, the whole list each time, at most 4 a second and only when it changed. All depths, in start order. `state` is a `RunState` (`todo` waits for a slot, `waiting` has an open approval request). `activity` is a few words, `null` when there is nothing to say. The last one comes before `turn/completed`. A `thread/resume` during the turn replays it.
- Browser and other native helpers: one holder, one host and one set of tabs for each thread. They end when the thread unloads.

Client tools (`dynamicTools`, 2026-12-13):

- A client registers its own tools on `thread/start` or `thread/resume`: `[{name, description, inputSchema}]` (`type: "function"` and other fields are ignored). The model sees them like any other tool. Their origin is `client` with the `clientInfo.name` from `initialize`.
- Names: letters, digits, `_` and `-`, starting with a letter, at most 64 characters, unique in any case, not `mcp__…`, and not a name the session already has. Any problem rejects the request with `-32602` and changes nothing. On `thread/resume` an empty list removes them and an absent one keeps them; during a turn the field is refused like `model`.
- A call goes to every subscriber as the server request `item/tool/call` (`{threadId, turnId, callId, namespace: null, tool, arguments}`). The tool waits for `{contentItems: [{type: "inputText", text} | {type: "inputImage", imageUrl}], success}`. `success: false` fails the call with its text. A `data:` image becomes an image block; another URL is passed on as text; other kinds are dropped. An error reply fails the call.
- Client tools are never gated: the client runs them and decides what to ask. They follow `--tools` and the deny list like plugin tools. The item is `dynamicToolCall`. No `active_flags` entry while a call runs.
- First answer wins, as for approvals. Interrupt, unload and shutdown fail the open call; a resume replays it.

Questions (`item/tool/requestUserInput`, 2026-12-13):

- The model's `AskUserQuestion` reaches the client only if the client sent `capabilities.requestUserInput: true` in `initialize`. That flag is ours; Codex has none. A thread asks when at least one of its subscribers set it. Otherwise the tool says there is no UI, as in print mode, so a client with no person behind it (a script, CI) never stalls a turn.
- The server request is Codex's `item/tool/requestUserInput`: `{threadId, turnId, itemId, questions: [{id, header, question, isOther, isSecret, options}], isBlocking: true, autoResolutionMs: null}`. `itemId` is the `AskUserQuestion` call id. Question ids are `q0`, `q1`, ... in order. `header` is the short form, `question` carries the detail after a blank line, `isOther` is `allow_custom`, `isSecret` is always false, and `options` carry `label`, `description` and `recommended` (ours) or are `null`.
- The reply is `{answers: {q0: {answers: ["..."]}}}`; the first entry is the answer, chosen label or free text. An empty map, an error reply, interrupt, unload or shutdown skip the questions, and the tool says so.
- While a question waits, the thread's `activeFlags` hold `waitingOnUserInput`. First answer wins, as for approvals; a resume replays the request.

Approval policy and sandbox (2026-12-13):

- `thread/start` and `thread/resume` take Codex's `approvalPolicy` (`untrusted`, `on-request`, `never`, and our `on-first-request`) and `sandbox` (`read-only`, `workspace-write`, `danger-full-access`). Defaults: `on-request` and `danger-full-access`, which is how app-server worked before. Codex's granular policy, `on-failure` and unknown names are rejected with `-32602` before anything changes. A resume without them keeps the thread's values; they are kept in memory only, so a thread loaded from disk starts with the defaults unless its resume names them.
- `on-request`: the workspace's mode decides, as before. `untrusted`: every tool the gate could ask about (Shell, Write, Edit and the other gated built-ins, MCP and plugin tools, native `act` and `dangerous` tools) asks, even what the mode lets run, such as a read-only shell command. A deny rule still blocks, and `acceptForSession` still holds. `never`: nothing is asked; what the mode would ask about runs, except a change to hoocode's own project config, which is blocked. The mode's deny rules still block. `on-first-request` (ours, 2026-12-15): like `on-request` until the person accepts one request in the thread (`accept` or `acceptForSession`); after that, what the mode would ask about runs without asking, except a change to hoocode's own project config, which still asks. A decline does not count, and the yes is kept in memory only, like the policy.
- hoocode has no OS sandbox, so `sandbox` limits file tools only, not shell commands. `read-only` blocks Write, Edit, built-in `Image` and `Video` (resume too) and native `act` and `dangerous` tools. `workspace-write` blocks a Write or Edit whose path leaves the cwd, a symlink included. The sandbox is checked before the mode, so it holds under `never`.
- Built-in `Image` under each policy: `untrusted` asks even when `auto_allow` names it; `on-request` asks unless `auto_allow` names it; `on-first-request` asks every time unless `acceptForSession` holds it (a yes to other tools does not cover it, and a yes to Image covers other tools); `never` blocks it unless `auto_allow` names it; `read-only` blocks it, `workspace-write` allows it. `acceptForSession` on Image holds for this thread and this mode. An MCP or plugin tool named `Image` is not this rule.
- The response reports them: `readOnly` and `workspaceWrite` (with `writableRoots: [cwd]`) carry `networkAccess: true`, since the network is not limited.

Run states (`state`, 2026-12-13):

- Threads and tool items carry `state`, one word a client shows without reading statuses, flags or glyphs: `todo`, `running`, `waiting`, `failed`, `stopped`, `done`. The field is ours; Codex has none. `RunState` in `hoocode-app-server-protocol` derives it, so the server and its tests use one rule.
- A thread: active with any `activeFlags` entry is `waiting`, else `running`. Idle takes the last turn: none is `todo`, completed is `done`, failed (or `systemError`) is `failed`, interrupted is `stopped`. A last turn left in progress on an idle thread was cut off, so it is `stopped`.
- Sent on `thread/status/changed` (every change, including a turn's end) and on every thread object from `thread/start`, `thread/resume` and `thread/read`. `thread/list` leaves it `null` for a thread it does not load, so listing never reads session files.
- A tool item: in progress is `running`, completed `done`, failed `failed`, declined `stopped` (a declined `dynamicToolCall` too, though its `status` says `failed`). An item is never `waiting`: an approval is asked before its item starts, so the wait shows on the thread and the request's `itemId` names the call.
- The TUI glyph for each state is in `hoocode-tui-glyphs` (`○ ◉ ◌ ⊗ ⊗ ●`); hoomate maps the words to its task emoji.

Model scope and effort over app-server:

- Precedence, first match wins: (1) explicit `effort`, used as sent and must be supported. (2) Scoped effort, when the request names a scoped model and switches to it. It is clamped, with no error. (3) Unchanged. Every check runs before any change, so a rejected request leaves the thread as it was.
- `model/list` puts scoped models first, with `category` and `alias`. Others follow with `hidden: true`, shown only with `includeHidden`.

| Error (all `-32602`) | Message |
|---|---|
| `model` not in scope | `model {name} is not in your scoped models ({list})` |
| `model` matches several entries | `"{name}" matches more than one scoped model: {list}. Use an alias or the full provider/id.` |
| `model` unknown or without auth (no scope) | `unknown or unavailable model {name}` |
| Bad effort name | `unknown effort {name}; use one of off, minimal, low, medium, high, xhigh, max` |
| Effort not supported | `effort {name} is not supported by {id}; supported efforts: {list}` |

Mapping: session = thread. One agent run = turn. User prompt = `userMessage`. Shell = `commandExecution`. Edit and Write = `fileChange`. Other tools = `dynamicToolCall`. A plugin or MCP tool is `dynamicToolCall` whatever its name. Tool items carry `origin` (the tool event's origin, as the JSON event gives it) and `render` (the plugin's hint), each written only when present (2026-11-19, PL-17 P5). Denied = `declined` (or `failed` for dynamic tools). `approvalPolicy` and `sandbox` report the thread's own values (below); `approvalsReviewer` is always `"user"`.

Plan updates and result files (2026-12-13, for hoomate's task checklist and results list):

- Plan: after each successful built-in `TodoWrite`, every subscriber gets Codex's `turn/plan/updated` notification: `{threadId, turnId, explanation: null, plan: [{step, status}]}`, the whole list each time. `step` is the item's `content`; `status` is `pending`, `inProgress` or `completed`. A failed or declined call, and a plugin or MCP tool named `TodoWrite`, send nothing. The plan is read from the call's arguments, not from the task store, which one app-server process shares across its threads. A client that resumes a thread gets, after the response (and after any open server requests), one `turn/plan/updated` per turn that set a plan, for the last 20 such turns, oldest first: each finished turn's last plan, rebuilt from the saved session under the id that turn has in `thread.turns`, then the running turn's latest plan under its live id. A later `TodoWrite` in a turn replaces that turn's plan. A saved session keeps no tool origin, so a rebuilt plan counts any successful saved `TodoWrite` call.
- Result files: when a turn ends, whatever its outcome, it gets one `resultFile` item per file a built-in `Write` or `Edit` changed without error: `{id, path, kind, title}`, sent as `item/started` and `item/completed` before `turn/completed` and kept in the turn's items. The item is ours; Codex has none. Order is first write; a file written twice is one item; a file gone by the end is left out. `path` is absolute. `kind` is from the extension: `markdown`, `html`, `image`, `pdf`, `code` or `other`. `title` is a Markdown file's first ATX heading (outside code fences and front matter, from its first 64 KiB), else the file name. Ids are `{turnId}-file-{n}`. `thread/read` and `thread/resume` rebuild them from the saved session (a running turn shows none until it ends). Files a shell command writes are not seen.

Tests: protocol serde round trips; faux-provider server tests; `schema_conformance` in `crates/hoocode-app-server/tests/it/server.rs` (ignored; schemas from `scripts/codex-schema.sh` into `target/codex-schema/`, never checked in). That check is not in CI (AG-27).

rpc (`--mode rpc`):

- No permission dialog. A gated tool is denied unless `auto_allow` lists it. Print and json do not gate (no UI).
- Warm subagent workers run headless. The pool sets `HOOCODE_INTERNAL_WARM_WORKER` (not a CLI flag). `HOOCODE_INTERNAL_APPROVALS_FAIL_CLOSED` marks fail-closed runs.
- A subagent child relays its approvals to its parent (`relays_clearance`).
- Dialog rules that still apply: a cancelled or aborted dialog denies. Abort, stdin EOF and session replacement deny every pending approval. An unknown answer id is ignored. The stdin reader never blocks.

## Decisions

| Date | Decision |
|---|---|
| 2027-01-01 | `CodeSearch` is removed (user: "its redundant and we can use shell"). The model searches with `rg` in Shell. Ripgrep is not bundled: where it is missing, `grep -rn` and `git grep` do the work |
| 2027-01-01 | `Shell:read-only` is a tool-list entry (`--tools`, `enabled_tools`, an agent's `tools`): Shell limited to commands that only read (the `safe_shell` list), blocked otherwise even with `skip_permissions`. An allow-list that names `CodeSearch` reads as it, so an agent that could only read and search still can only read and search. A deny-list entry for `CodeSearch` does nothing. `explore` and `plan` use it |
| 2027-01-01 | `Image` and `Video` are core tools (user): on by default, in every mode and in `general-purpose`. Each one still asks, and where nobody can answer it is blocked unless `auto_allow` names it. Supersedes "off by default" and "not in print, json or subagent runs" of 2026-12-23. Print and json wait for the file, as a run does not end while background work is open |
| 2027-01-01 | With no model tagged, `Image` and `Video` use the first verified model a login can use; the approval names it. With no such login the tool is left out of the prompt, so it costs nothing, and joins at the next prompt after a login |
| 2026-12-25 | An image quota or rate-limit failure holds back `Image` calls for that model and size for 45 s (Agnes refused 4K and made 2K seconds later), before the user is asked. It is kept in the provider health record under its own key (`image:<provider>/<model>:<size>`), so it never stops chat subagents, and a chat reply never clears it. A record inside the tool was the other option: it would be lost on `/new` or be a second process-wide one |
| 2026-12-25 | `Image` takes an optional `size` (`1K`, `2K`, `4K`; default 1K). What a model makes is `resolutions` in `image-models.json`, the one place; only Agnes has more than 1K. Another size is refused before the user is asked, never lowered in silence. The image caps went from 20 MB to 64 MB, since a 4K PNG can pass 20 MB; `Video` sources stay at 20 MB, as they are uploaded unscaled |
| 2026-12-25 | An `Image` edit with no `aspect_ratio` takes the ratio closest to its source, picked in preflight so the approval shows it. Agnes made a 1024x1024 of a 1312x736 source. Only models with `sizes: true` get it: a hosted chat model sees the source, and a ratio in words would reshape a 4:3 picture it might keep. Every edit that loses the source's shape says so, whatever the model |
| 2026-12-25 | Video is its own built-in tool, not a mode of `Image`: a job costs money, so it has a job id, a record on disk and `resume` |
| 2026-12-25 | Every video create asks. No "always" is offered or kept, `skip_permissions` is ignored, and app-server `never` blocks it. A mode's `auto_allow` still allows it: the user sets that on purpose. `resume` does not ask |
| 2026-12-25 | A create is sent once and never retried. A lost reply leaves the record at `creating`; the user is told it may have been charged and to check their Magic Hour library |
| 2026-12-25 | If the job id cannot be saved after the create, the run still polls and every result names the job id |
| 2026-12-25 | Video models are never chat models, as image-only ones: no `--model`, cycling, scope, `set_model`, restore or subagent |
| 2026-12-25 | Only 16:9 is offered until other shapes pass the live check |
| 2026-10-01 | `hoocode app-server` speaks the Codex app-server wire format, in both directions. MIT only. |
| 2026-10-07 | DocSearch searches live capabilities only, with an in-process BM25 index. `embsearch` is not linked. |
| 2026-10-07 | Scheduled prompts run only in an open interactive session. A task fires only in the process that created it, until that process exits. |
| 2026-10-07 | A prompt due while busy runs at the next idle tick within 10 minutes. After that it is skipped with a notice. |
| 2026-10-08 | MCP is built on rmcp. Transports are stdio and Streamable HTTP. HTTP+SSE is dropped. |
| 2026-10-08 | MCP folder trust, no per-tool prompts. Trust re-asks when a server's command, args or URL changes. |
| 2026-10-09 | `scopedModels` is the one model-scope key. Categories and effort are per entry. Project list replaces global. |
| 2026-10-09 | Subagents use only scoped models when a scope exists. Explicit asks beat the frontmatter pin. |
| 2026-10-14 | Version check and turn chime are the only extras built. Thinking escalation, `/learn`, teams, voice, `/share` and telemetry are out. |
| 2026-11-02 | No migration from `enabledModels` or `modelCategories`. The old keys are ignored. |
| 2026-11-06 | The category key is `c`, bare letter, in `/scoped-models`. |
| 2026-11-06 | rpc fails closed: a gated tool is denied unless `auto_allow` lists it. Approval dialogs over rpc are not built. |
| 2026-11-07 | `DocSearch` is removed (with single-view decision 7): discovery via the prompt skill/agent listing, `Read`, CLI help and user pages. AG-19 closed as No. Code removal with the robustness matrix is the next session. |
| 2026-11-11 | Pinned client identity (the table above) stays as source constants. A person refreshes them by hand in a normal PR, when a provider refuses the old value or at each minor release, whichever comes first. No runtime fetch. No new env override. (AU-6) |
| 2026-11-11 | OAuth `state` is kept as built. Anthropic and Google send the PKCE verifier as `state`; ChatGPT sends a random UUID. Not verified against each provider's own client: the Claude Code login could not be read for how it builds `state` (its authorize endpoints were checked). Code unchanged. Risk: the verifier is in the authorize URL, so it can show in browser history and logs, which weakens PKCE against a leaked code. The redirect goes to a loopback address, and the code is single-use and short-lived. Revisit if a provider rejects it, or when someone can compare with the provider's client. (AU-7) |
| 2026-11-19 | Tool items carry the tool event's `origin` and `render` (additive, written only when present). The item kind follows the origin: a plugin or MCP tool is `dynamicToolCall` even when its name is `Shell`, `Edit` or `Write`. History replay has no origin, so its items carry none. |
| 2026-12-13 | App-server clients register their own tools (`dynamicTools` on `thread/start` and `thread/resume`), called back as Codex's `item/tool/call` server request. Codex's public schema has no registration field, so `dynamicTools` with `name`, `description`, `inputSchema` is ours. The origin is the new `client` kind. Client tools are not gated. For hoomate's channel agent (replaces its `<task>` text parsing). |
| 2026-12-13 | `AskUserQuestion` reaches app-server clients as Codex's `item/tool/requestUserInput`, only for clients that send `capabilities.requestUserInput` at `initialize` (ours). Options were: a flag at connect, a flag per thread, or always with a timeout. A flag at connect keeps headless clients from waiting on a question nobody can answer and gives a client one switch. `recommended` on options is ours. |
| 2026-12-13 | `approvalPolicy` and `sandbox` on `thread/start` and `thread/resume`, mapped onto hoocode's permission rules rather than an OS sandbox (the user's pick). The sandbox limits file tools only and is checked first; `untrusted` asks for every gated tool; `never` asks nothing but still blocks project-config writes. Kept in memory, like client tools. |
| 2026-12-15 | `on-first-request` approval policy (ours) for hoomate's "Ask once per task": ask until the person accepts one request in the thread, then run what the mode would ask about. Project-config writes still ask; a decline doesn't count; memory only. Options were a hoomate-side auto-approve (the host answers later requests itself) or a policy here. A policy keeps the rule where the gate is, so the thread never sends requests nobody needs to see. |
| 2026-12-13 | Threads and tool items carry `state` (ours): `todo`, `running`, `waiting`, `failed`, `stopped`, `done`. Options were a state on threads only, or on threads and tool items; and `failed` folded into `stopped`, or apart. The user chose threads and items, with `failed` apart from `stopped` so the root cause is clear. `thread/list` leaves it `null` for unloaded threads. |
| 2026-11-19 | Tool names follow plugins.md Naming and identity (option D). The origin is structured. A plugin's WASM tools use the names the plugin declares (`WebFetch`, `WebSearch` for webtools). MCP tools are `mcp__<server>__<tool>`. Old `ext_*` and `mcp_*` names are removed with no aliases. Tool selectors are in plugins.md. PL-17. |
| 2026-12-13 | Plan updates are Codex's `turn/plan/updated`, sent after each successful `TodoWrite` and replayed on a mid-turn resume; result files are our own `resultFile` item, one per file a built-in `Write` or `Edit` changed, sent when the turn ends with a kind and a title. Options were a step state word from `RunState` (needs that change first); title and kind on `fileChange` items (clients dedupe); a `resultFile` after each write (repeats); and a folder scan to catch shell output (slow, noisy). The user chose Codex's shape, one item per file at turn end, and Write/Edit only. |
| 2026-12-15 | `developerInstructions` on `thread/start` and `thread/resume` is added to the thread's system prompt. Before this it was accepted and dropped, so hoomate's workers never saw their instructions (found by hoomate's live end-to-end run). `baseInstructions` stays unused. |
| 2026-12-17 | `thread/resume` replays the last plan of each of the last 20 turns that set one, oldest first, not only the running turn's, so a client (hoomate) can keep plan history. Plans are rebuilt from the saved session, keyed by the turn ids `thread.turns` gives; an in-memory list per thread was the other option, but its live turn ids do not match the rebuilt `turn-N` ids of finished turns and it is lost on restart. The TUI still shows only the current plan. |
| 2026-12-17 | Context GC is cache-aware: stubs land in one batch per pressure tier (60%/80%) and are frozen, keyed by call id + content fingerprint, each result paired with the nearest earlier call of its id (providers reuse `call_0`); below 60% nothing already sent changes. Why: 34 of 35 subagent cache misses came from per-call stubbing. |
| 2026-12-21 | The TUI and the app-server rebuild share one injected-message detector in `hoocode-agent-types` (`is_injected_message`), matched on the loop's message headers. A typed message that starts with an exact header (for example a pasted `A background tool failed unexpectedly: …`) is therefore treated as injected. Known limitation: the real fix is a structural marker on the saved message, not more header matching. |
| 2026-12-23 | The tool is `Image`, with `action` (`create` or `edit`), `prompt`, `source_image` (a path or an id like `img-1`; required for edit, refused for create) and `aspect_ratio` (`1:1`, `3:2`, `2:3`, `16:9`, `9:16`). Decided with the user. Every call saves a new file; the source is never changed. |
| 2026-12-23 | One gate for Image. It always asks, even with `skip_permissions`, until the person picks Always, which lasts for this session in this mode only. `auto_allow` can still name it. Decided with the user. |
| 2026-12-23 | Image runs in the background. The result comes back as a message with the path when it is done. There is no output tool: the file is the output and `Read` shows it. At most 2 run at once. Decided with the user. |
| 2026-12-23 | The model is the one tagged `image` in `scopedModels` (`"image": "also"` or `"only"`), not a category. One entry at most, and the alias `image` is reserved. Decided with the user. |
| 2026-12-23 | Only verified image models can be used: the list is `image-models.json`, and a row is added only after the live check passes. Decided with the user. |
| 2026-12-23 | Image is build mode only, and not in print, json or subagent runs. It is off by default (`enableImage`). It works in the TUI, rpc and app-server. Decided with the user. |
| 2026-12-23 | No retry and no fallback to another model when an image fails. The failure says why and ends with `Not retried.`. Decided with the user. |
| 2026-12-25 | Image-only REST models (Cloudflare `flux-2-klein-4b`, Agnes `agnes-image-2.5-flash`) are image providers: modules in `hoocode-ai-provider-openai` (`images/`), no new crate and no chat provider. Decided with the user. |
| 2026-12-25 | An image-only model is marked by its `api` (`IMAGE_ONLY_APIS` in `hoocode-ai-types`). It is in the catalog and `/scoped-models`, and never a chat model. |
| 2026-12-25 | The Cloudflare account id is not stored: `CLOUDFLARE_ACCOUNT_ID`, else the one account the token lists. A Global API key (`cfk_`) is refused. |
| 2026-12-25 | The `Image` tool's text asks the chat model for one rich prompt: exact wording in quotes, counts stated, what should be there, and `Read` when the content matters. Decided with the user. |
| 2026-12-25 | The chat model looks at each finished image once with `Read`, says what is wrong, and does not make another unless asked. Replaces "`Read` when the content matters": pictures were reported unseen. It costs the tokens of one image. Decided with the user. |
| 2026-12-23 | `Image` is a row of the Tools list in `/settings`, with its schema cost, and its value is `enableImage`. `/scoped-models` (the `i` tag) is the one home for its model. The Image row shows the tagged model. Decided with the user. |
| 2027-01-02 | Without `scopedModels`, a category stays on the session's provider, and leaves the session's model only for one at half its price or less (Models and scoped models). Found live: one OpenCode key serves Go and Zen, and the subagents of a Muse Ember session on Go were sent to `gpt-5.4-mini` and `gpt-5.4-pro` on Zen, which bills per use and had them switched off; then `explore` ran on a model 16% cheaper that called tools which do not exist. A model whose access is switched off also retries on the session's model |
| 2027-01-02 | One model for each kind of work, in the words of the work (look-up, build, hard) and not of the model (fast, standard, capable). Measured live on Muse Ember with three chosen models: 11 of 12 kinds of work already got the right model. Work that had failed twice stayed on the building model 4 times of 4. With the rule written as two cases it went to the hard model 6 times of 6, and work that had failed once stayed 6 times of 6. |
| 2027-01-02 | With nothing chosen, agents run on the main chat's model. Supersedes the pick at half price of the same day: the person could not see it, and a cheaper model is one key away in `/model`. |
| 2027-01-02 | Esc on a reply leaves background calls running (`hoocode-agent-loop`), and calls that end together come back as one message. |
| 2027-01-02 | App-server: a subagent's approval goes to the thread's clients, on Codex's own two requests with an added `subagent` object, not on a new method: an older client still shows and answers it. Before, it was denied with "no UI to ask". |
| 2027-01-02 | App-server: `approvalPolicy` and `sandbox` bind a thread's subagents. Before, they bound the thread's own calls only, so a `read-only` thread could write through a subagent. |
| 2027-01-02 | App-server: `turn/subagents/updated` is a whole list, as `turn/plan/updated` is, not one item for each subagent: a client draws it as it is and cannot miss a change. |

## Open

| ID | Item | Size | Trigger or gate | Design notes |
|---|---|---|---|---|
| AG-2 | Decide MCP schema deferral | M | Measured token cost of MCP schemas | `deferMcpSchemas` (default true) has no consumer. Either map it to the provider `defer_loading` field (exists in `hoocode-ai-types`) or delete the key. Plain-content tool results (M2) come first, measured. |
| AG-3 | Delete the dead `packages` setting | S | None | `settings/manager.rs` ~882-906 has accessors with no callers. Remove them and their tests. |
| AG-9 | Publish the OAuth Client ID Metadata document | S | An OAuth MCP server needs CIMD | `CLIENT_METADATA_URL` points at a file that is not in this repo. Publish `oauth-client.json` on the Pages site, or rely on dynamic registration and say so. |
| AG-10 | MCP conformance run and manual runs | M | Before MCP counts as done | Run the conformance suite in CI. Do one manual run each against a real stdio server and a real OAuth server. Pin and state the spec version we claim. |
| AG-11 | Verify the unchecked MCP, plugin and scope rules | S | None | Check: print and rpc wait 10 s for trusted servers; tool-list change at next turn; `Authorization` 401 text; git input hardening; npm refusal; elicitation decline in print and rpc; `hoo-config.json` mode rule (`auto_allow` is unioned); scoped-model alias, untagged and frontmatter-precedence rules. Add tests or mark not built. |
| AG-12 | Wire `/goal` to the auto loop | M | User asks for `/goal` | `StartAutoLoop` maps to `None` in `hoocode-code-modes/src/extension.rs` (~457). Add a listener that calls the `/loop auto` path. |
| AG-13 | `/grill` skips its questions in the loop | S | With AG-12 | Not done. |
| AG-14 | Stale-lock fix with `flock` | S | Two processes take over one stale lock | Use `File::try_lock`, which needs Rust 1.89. The workspace MSRV is 1.95 since PL-7, so this is no longer blocked. |
| AG-15 | Cron batch 2 | M | None | Keep a one-shot until delivered. Add busy guards (retry, session op, attached view). Split the `/cd` store: tick uses the current cwd, tools use the start cwd. Handle a corrupt store. Handle DST. |
| AG-16 | Off switch for the three Cron tools | S | Measured token cost | Add a setting. Interactive default stays on. |
| AG-17 | Decide `/learn` | S | None | The tip shows as unavailable (`tips.rs`). Remove the tip, or build the command. Decision says no. |
| AG-18 | Thinking escalation | S | A way to measure its effect | Config is merged at `hoocode-code-modes/src/config.rs` (~69-78) but never applied. Apply it or delete the read. |
| AG-19 | Remove `DocSearch` (was: index docs) | S | Decided 2026-11-07 | Remove the tool (with UI-21 decision 7) instead of indexing `docs/user/`. Code removal with the robustness matrix is the next session. |
| AG-20 | Semantic code search (`CodeSearch` and its seam are gone since 2027-01-01) | L | User asks for semantic search | Build the `embsearch` daemon client behind the `EmbsearchService` seam (line JSON over stdio). Make `--enable-semantic-index` do something. Fall back to keyword search with a reason. Until then, remove the flag or keep the "not available" message. |
| AG-21 | Un-defer MCP Apps | L | A tool the user relies on ships a `ui://` resource | Declare `text/html;profile=mcp-app`. Read `_meta.ui.resourceUri`. Serve a host page on `127.0.0.1` with a session token. Use a sandboxed iframe on a second origin. Open links only after confirmation. Done when a headless Chromium test passes, with CSP and origin tests. App tool calls use the same rules as model calls. |
| AG-22 | app-server: WebSocket on TCP with a token | M | Remote clients | Bind to loopback by default. Require a token. |
| AG-23 | app-server: `item/tool/requestUserInput` | M | A client needs it | Built 2026-12-13 (Questions, above). |
| AG-24 | app-server: thread fork, archive and name | M | Client need | Not built. |
| AG-25 | app-server: daemon start and stop, idle timeout, launchd | L | Headless use | No daemon subcommand exists. |
| AG-26 | app-server: profiles and worker processes | L | Multi-profile use | One worker per (profile, workspace). Not built. |
| AG-27 | app-server schema check in CI | S | Decision | Add a CI step that runs `scripts/codex-schema.sh` and the ignored `schema_conformance` test. Schemas stay generated, never checked in. |

## Not doing

- Legacy MCP HTTP+SSE servers; MCP sampling, roots and logging; MCP registry browsing (`server.json`); MCP Tasks and Skills extensions; `/mcp import` and reading other tools' MCP config files.
- Being an MCP server (app-server is our server side).
- The `packages` setting (AG-3 deletes it).
- `SearchSkills` (skills stay in the prompt); linking `embsearch` (ONNX, about 40 MB); indexing docs (AG-19 decided 2026-11-07: remove `DocSearch`).
- Porting the hoocode web layer (`.webtoolsignore`, cache, notes); linking webtools crates into the hoocode binary (they ship in the webtools plugin); provider-native web search for now.
- Copilot canvas host; `/share` and HTML export; voice; teams client; `/learn`.
- Install telemetry that sends anything; thinking escalation until AG-18 is decided.
- Headless schedules in a daemon; cron syntax beyond the ported matcher (seconds, `L`, `#`, nicknames).
- Category picks for the main model; a separate settings key for the picker.
- rpc approval dialogs (`RpcPermissionUi`); `confirm`, `input` and `editor` dialogs over rpc; an rpc host for `AskUserQuestion`; "Always" over server protocols.
- Chime for MCP elicitation.
- app-server methods `collaborationMode/list`, `hooks/list`, `config/read`, `plugin/list` (left unimplemented; the Codex TUI accepts `method not found` for them).
