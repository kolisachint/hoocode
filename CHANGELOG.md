# Changelog

All notable changes to hoocode are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed: a subagent's approval reaches you (2027-01-02)
- **In apps built on `hoocode app-server`, a subagent that needs your approval asks you,** however deep it runs. The request says which subagent asks and what it works on, and your answer goes back to that one. Before, it was refused without asking.
- **A subagent keeps to its thread's limits.** In a read-only thread it could still write files.
- **"Always" answers the other open questions that it covers.** Several subagents that asked for the same thing at once each needed an answer.
- **"Always" for `Image`, given to a subagent, holds for the session.** It asked again for every picture.
- **The time you take to answer no longer counts against a subagent's time limit.**
- **A question goes away when the subagent behind it ends,** also when that one runs inside another subagent.

### Added for apps on `hoocode app-server` (2027-01-02)
- **`turn/subagents/updated`:** the subagents of a turn at every depth, with what each does, and which one waits for you.
- **The browser tools work there,** when `enableBrowser` is on. Each thread has its own browser, and an approval names the web page.

### Fixed (2027-01-02)
- **`BrowserSnapshot` right after a click reads the new page.** An agent that clicked a link or sent a form and looked at once got the old page's text under the new address. A click or Enter now also says where the tab went.

## [1.0.33] - 2027-01-02

### Changed: one naming rule for tools (2027-01-02)
- **The browser tools are `BrowserOpen`, `BrowserSnapshot`, `BrowserAct`, `BrowserScreenshot`, `BrowserTabs`, `BrowserWait`, `BrowserNav` and `BrowserEval`,** like `WebFetch` and every other tool of hoocode. The old names (`browser_open`) still work in permission rules, modes, agents and `--tools`.
- **A call to an MCP server shows the tool and its server:** `● create_issue mcp:github`, not `mcp__github__create_issue mcp:github`.
- The browser's environment variables are `HOOCODE_BROWSER_...`. `HOO_BROWSER_...` still works.

### Fixed: web, browser and MCP tools, tested end to end (2027-01-02)
- **Browser results are plain text.** Each one carried about 1,400 characters of internal data that you paid for.
- **The browser comes back after Chrome closes or is missing.** It stayed dead for the rest of the session, and did not say why.
- **A browser approval says what will happen:** `BrowserAct fill e8 "Sam"`, and the whole script for `BrowserEval`.
- **An MCP server that does not start says why,** when hoocode starts and in `/mcp`: its own last words, a refused connection or a missing command. `/reload` tries it again, and reads an edited `mcp.json`.
- **A very long MCP or browser result no longer fills the chat.** It is cut at your tool output limit, and the whole text is in a file the agent can search.
- **Tools that an MCP server adds while it runs are there in the next turn.**
- **`WebFetch` reads the whole page.** It lost text on pages with several articles, tables or plain forms.
- **`WebFetch` takes `example.com`,** and says in plain words why it cannot open an address.

### Fixed: what the installed 1.0.32 showed wrong (2027-01-02)
- **The approval card names a deep agent by its task** (`from Level one › Level two › Level three`), also when the question comes up before the agent's own report. `o` opens that agent.
- **After ctrl+c the bottom line says which agents and pictures keep running,** and that `ctrl+x x` stops them. Before, it named the shell jobs only.
- **A long reason under a failed row ends in `…`.** On a narrow screen it could end in `[`, half of a colour code.
- **An agent's report is no longer lost on a busy computer.** An agent that waited for a helper could hear of the same result twice, and its last words became "already included" in place of its report.
- **`/session` keeps a long file path in its own column.**
- **An agent's report no longer counts as a message from you** in `/session` and in the quit question, and `/fork` does not offer it.
- **A long command keeps its start** (`Shell ls -la && find…`). One that named a path could show only its end (`…/*'`).
- **`done · 6 failed calls` counts the red rows you can see.** What failed inside an agent is in that agent.
- **`/tree` says `background` for a shell job that goes on,** not `exit 0`, and on a wide screen it shows the picked message, not only its first words.

## [1.0.32] - 2027-01-02

### Changed: one list for everything that runs (2027-01-02)
- **Agents, shell jobs, pictures and clips are in one list above the prompt, at every depth.** Before, only the agents you started yourself were counted, and the rest sat in tabs. A shell job shows what it does and its newest line, not its whole command.
- **`ctrl+x` and a number goes into a task, `esc` goes up one level.** The path at the top says where you are (`main › Review cart › Review tax`).
- **`esc` stops the reply and nothing else.** Agents in the background go on. `ctrl+x x` stops them all; shell jobs are never stopped this way.
- **Quitting names what would stop,** agents too, and Enter does not answer that question by accident.
- **One row for work that was started, and one report when it ends.** The row says how it ended.

### Changed: the approval card (2027-01-02)
- **It says what the call writes or reaches, and which agent asks.** "Always" is not offered for a command with several parts. Keys you were typing when the card came up do not answer it.

### Changed: one model for each kind of work (2027-01-02)
- **`/model` shows six rows:** main chat, look-ups, building, hard problems, pictures, video. Agents use only what you chose there, and your main chat's model for a row you left alone. They no longer move to a cheaper model of the same provider by themselves. Your `scopedModels` still work, and `/scoped-models` opens the same pane.
- **Work that failed twice goes to your model for hard problems.** On Muse Ember it used to stay on the building model.
- The model names a kind of work for an agent, not a model.

### Changed: small things (2027-01-02)
- A slash command typed in full runs, whatever the menu has picked. `/mcp` and `/theme` are in the menu.
- Search in `/settings` finds settings inside groups, and Space changes them there.
- `/tree` names rows as the chat does. An agent's report is a `Report` row, not yours. Chat search says how many it found and where you are.
- `/compact` says what it saved, and leaves the chat alone when it would save nothing.

### Changed: key names in `keybindings.json` (2027-01-02)
- **New:** `app.tasks.go1` to `go9`, `app.tasks.main`, `app.tasks.stopAll`, `app.panel.unfold`, `app.panel.fold`, `app.inside.up`, `app.inside.next`, `app.inside.stop`, `app.inside.copy`, `app.scroll.openFile`, `app.permission.open`, `app.models.effort`, `app.models.reset`.
- **Gone:** `app.tasks.cycleForward`, `app.tasks.cycleBackward`, `app.panel.nextTab`, `app.panel.prevTab`, `app.subagent.attach`, `app.subagent.detach`, and `app.models.save`, `enableAll`, `clearAll`, `toggleProvider`, `reorderUp`, `reorderDown`, `category`, `image` and `video`.

## [1.0.31] - 2027-01-02

### Added: web and browser tools in hoocode itself (2027-01-01)
- **`WebFetch` and `WebSearch` are built in, and off.** Turn them on in `/settings`, Tools, `[group] Web`, or with `"enableWeb": true` in your user settings. Search needs no key (DuckDuckGo); Brave, Tavily and SearXNG are set under `web`. Each new site asks first, and private addresses are refused.
- **The browser is built in, and off.** `[group] Browser` in the same place, or `"enableBrowser": true`. It drives the Chrome or Chromium you have. macOS and Linux.
- **The `webtools` and `hoo-browser` plugins are no longer needed.** They keep working while the built-in group is off. When it is on the plugin is not used, and hoocode says so. Your search keys and browser logins carry over. A permission rule written as `plugin:webtools/WebFetch` must become `WebFetch`.
- A plugin helper that cannot start says why at once, instead of timing out.

### Changed: `Image` and `Video` are core tools (2027-01-01)
- **On by default, in every mode and in subagents.** The model has them as soon as a login can make an image or a video, with no model to pick first. Each one still asks, and `--print` makes one only when `auto_allow` names the tool. Turn them off with `"enableImage": false` and `"enableVideo": false`.

### Removed: `CodeSearch` (2027-01-01)
- **The model searches with `rg` in Shell.** Tool lists, modes and subagents that name `CodeSearch` (or Claude's `Grep` and `Glob`) get `Shell:read-only`: a Shell that runs only commands that read. Use it yourself with `--tools Read,Shell:read-only`.
- The "Semantic search" switch is gone from `/settings`. It did nothing.

### Fixed: subagents ran on a provider you did not choose (2027-01-02)
- **Without scoped models, a subagent stays on your session's provider.** It runs on the model you picked, or on one that costs at most half as much. One OpenCode key serves both Go and Zen, so a Go session's subagents could be sent to a Zen model that bills per use. An agent's `fast`, `standard` or `capable` is now read against your session's model, at every depth.
- **A model your account has switched off** no longer fails the subagent: it runs once more on your session's model.

## [1.0.30] - 2026-12-25

### Fixed: a turn whose retry worked (2026-12-26)
- **The app server no longer ends a turn as failed when a retry got through.** After a rate limit or another passing error, hoomate and other clients showed a task as stopped although its answer was there. A turn is failed only when its last message is an error.

## [1.0.29] - 2026-12-25

### Added: image size (2026-12-25)
- **The `Image` tool takes `size`: `1K` (the default), `2K` or `4K`.** Agnes makes all three; another model refuses 2K and 4K before you are asked. The approval shows the size.
- **Images up to 64 MB** can be received and edited (was 20 MB), since a 4K PNG can be that large.

### Changed: images are checked (2026-12-25)
- **The model looks at each finished image once** before it reports it, and says what is wrong. It does not make another unless you ask.

### Changed: image quota errors (2026-12-25)
- **After an image hits a quota or rate limit, the next `Image` call for that model and size is refused for 45 seconds,** before you are asked, with the provider's message. Another size may still work. An image that works ends it; chat and subagents are not affected.

### Fixed: an image edit keeps its shape (2026-12-25)
- **An `Image` edit with no `aspect_ratio` uses the ratio closest to the source.** Agnes made a square of a wide picture. The approval shows the ratio, and a result that lost the source's shape says so.

### Fixed: large pictures with auto-resize off (2026-12-25)
- **`Read` resizes a picture that is over the inline limit even with `images.autoResize` off.** A provider would refuse it.

## [1.0.28] - 2026-12-25

### Added: the `Video` tool
- **Short videos from text, or from a picture,** with Magic Hour (`ltx-2.5`, `MAGIC_HOUR_API_KEY`).
  Off by default. Every video asks first and shows the estimated credits; there is no "always".
- **`/scoped-models` has a `v` key** for the video model, and `/settings`, Tools has a **Video** row.
- **A charged job can be fetched later** with `action: "resume"`; it is never created twice.
  A session that opens with an unfinished one says so.

## [1.0.27] - 2026-12-25

### Added: image-only providers (2026-12-25)
- **Cloudflare Workers AI (`flux-2-klein-4b`) and Agnes AI (`agnes-image-2.5-flash`)** make and edit images for the `Image` tool. Sign in with `/login` → API key (`CLOUDFLARE_API_KEY`, `AGNES_API_KEY`), then tag the model with `i` in `/scoped-models`. They are never chat models.
- **The `Image` tool asks for a better prompt:** one detailed description, exact wording in quotes, counts stated, and a `Read` of the result when the content matters.

### Fixed: image model tag (2026-12-25)
- **The `i` image key shows in `/scoped-models`' hint row** on a verified or tagged row, without `f1`. The settings row's detail says to press it there.
- **`/scoped-models`, `/settings` and tagging read the saved settings now,** as the Image tool does. A `/reload` keeps `--models` for the run.
- **`--models` keeps the saved image model** (as `only`, or `also` when the flag names it).

## [1.0.26] - 2026-12-23

### Changed: Image is in the Tools list (2026-12-23)
- **`Image` is a row of the Tools list** in `/settings`, with its schema cost. It replaces the top-level row and still uses `enableImage`. The row names the model tagged in `/scoped-models`, or says none is set yet.
- **Search `image` in `/scoped-models`** to list the image models first. To tag one: move to it, press `esc` twice, `i`, then `s` to save.
- **The Images category is `Image display`.** Block images now says an Image tool edit still uploads its source, after you approve it.

### Fixed: Tools list fixes (2026-12-23)
- **A toggle holds when you reopen the Tools list**, and the count on the Tools row is current.
- **A repo's `enableImage` wins.** Image follows it, and the status says when the repo keeps Image off or on.
- **Image no longer copies a repo's `disabledTools` into your settings.**
- **Esc after a search keeps the cursor on the same model** in `/scoped-models`.

### Fixed: a failed image says why (2026-12-23)
- **The provider's reason is shown when an image call fails** (for example `moderation_blocked`), in place of "the model answered without an image". When the provider gives no reason, the message says so. After a refusal the model is told not to reword the prompt to get around it.
- **The `Image` tool's description guides the prompt**: keep the user's subject, warn before asking for real, named people, and say what an edit must leave alone.

## [1.0.25] - 2026-12-23

### Added: images (2026-12-23)
- **`Image` tool, off by default.** Turn it on in `/settings` (Image), then pick an image model. The model creates a picture, or edits one you name (`img-1`), in the background. Each image asks first, even with skip permissions; Always lasts for the session. New files go to the session's `images` folder. Tag the image model in `/scoped-models` with `i`. Only verified models are offered (create only for some). It uses the provider's quota, and an edit uploads your image to that provider. See [images](docs/user/configuration.md#images).
- **Image jobs in the task panel's Agents tab**: the model, the run clock, then `done`, the failure reason or `cancelled`. `x` twice stops a running one.

### Fixed: provider `maxRetries: 0` reaches Codex chat (2026-12-23)
- **`maxRetries: 0` now also turns off retries for Codex chat.** It was ignored there before; the request is sent once.

## [1.0.24] - 2026-12-22

### Fixed: image settings apply at once (2026-12-23)
- **Toggling images in Settings now takes effect mid-session**: turning "show images" on converts on-screen JPEG/WebP/GIF results and new blocks use the new value (the image width setting had the same fix).

### Fixed: follow-ups send pasted content (2026-12-23)
- **Ctrl+X F sends what a normal submit sends**: a queued follow-up with a pasted image or collapsed paste now carries the image path / pasted text, not the literal `[image #1 ...]` / `[paste #1 ...]` marker.

### Fixed: images and links in the Rex terminal (2026-12-22)
- **Rex is recognised**, so PNG images from tool results are drawn and links are clickable (tmux inside Rex still gets text).
- **JPEG, WebP and GIF tool results in kitty-protocol terminals are drawn as pictures**: converted to PNG off the UI thread when their block is on screen (EXIF rotation applied, capped at 1200 px), in place of the `[Image: ...]` line they used to keep. The inline screen (`HOOCODE_FULLSCREEN=0`) still shows the line, since its finished rows are already in the terminal's scrollback. Images in finished tool results older than the newest 50 that were never on screen keep their `[Image: ...]` line.

## [1.0.23] - 2026-12-21

### Added: Claude Opus 5.6 and Sonnet 5.6 (2026-12-21)
- **`anthropic/claude-opus-5-6` and `anthropic/claude-sonnet-5-6`**, for subscription logins and API keys. Subscription requests now identify as Claude Code 2.1.354, the first version that has these models.
- **Compaction on the newest models.** Opus 5.6, Sonnet 5.6 and Fable 5.2 reject replayed thinking after earlier history changes. hoocode asks the API to drop those blocks instead.
- **`max` thinking level** for Claude models that support it: `--thinking max`, settings, the pickers, subagent `effort`, rpc and app-server.
- **The default Anthropic model is now `claude-opus-5-6`** (was `claude-opus-4-7`).
- **Fixed: thinking off on Sonnet 5.5** no longer sends `thinking: disabled`, which the API rejects.

## [1.0.22] - 2026-12-21

### Fixed: app-server threads keep one turn when a background result arrives (2026-12-21)
- **A background result no longer splits an app-server thread into a second turn.** `thread/read` and `thread/resume` rebuilt a turn for every user message in the saved session, including the notices the agent loop injects on its own (a background subagent's result, a finished shell job's wake, a failed background tool). Those messages now stay in the turn they arrived in and are not items; the rebuild shares one detector with the TUI (`hoocode-agent-types`). A typed prompt still starts a new turn. A steer (`turn/steer`) still splits the turn on rebuild.

### Fixed: the in-app changelog shows 1.0.x releases again (2026-12-21)
- **Releases 1.0.9 to 1.0.21 now have their own `## [x.y.z]` sections.** Their entries sat under `[Unreleased]`, which the in-app changelog skips, so the startup "what's new" notice named 1.0.0 and `/changelog` showed none of them. Each entry now sits under the first release that contained its change.
- **A release moves `[Unreleased]` into its own version section.** `scripts/bump_changelog.py` runs in `release.yml` at bump time, so a new release's entries leave `[Unreleased]` empty for the next cycle. `/changelog` now lists the newest version first, like the file and the startup notice.

## [1.0.21] - 2026-12-20

### Fixed: injected results draw one dim row (2026-12-20)
- **A background tool's result or failure is no longer a typed prompt.** Its result with no run handle drew as a `›` prompt with the raw header. Now it is one dim row, ` ● <tool> finished`, and a failure is ` ⊗ <tool> failed`, or ` ⊗ background tool failed: <reason>` for an unexpected one. It stays out of the prompt history, and mid-run it folds into the running turn, as a notice does.
- **A background resume that fails is answered like a fresh one.** Its failure is a notification with the run's own id, not an error result.

### Fixed: the plan stays when a background result arrives (2026-12-20)
- **A background result no longer clears the task plan.** Each message the agent loop injects (a background subagent's notice, a finished shell job's wake, a background tool's failure) counted as a new turn. Three of them with no TodoWrite in between dropped an open plan, and an all-done plan went at once. Only a message the person types starts a new turn now. A typed prompt still resets the plan, and an open plan still goes after three typed messages with no TodoWrite. A finished subagent's row in the Agents tab stays through a notice too.

### Fixed: a background resume reports like a fresh background run (2026-12-20)
- **A background resume's notice has the fresh run's shape.** It opens with the run's handle, `explore#2 ("…") finished ● — …`, so the notice gets its glance header, and the report is handed over with it. Before, the notice had the foreground shape, and an `AgentOutput` after it sent the whole report a second time. A foreground resume is unchanged.

### Fixed: background notices fold into the running turn (2026-12-20)
- **A notice that arrives mid-run no longer splits the turn.** A background subagent's result arriving while the agent runs used to land the turn early, splitting its time and cost. It now folds into the running turn: no new turn begins, the open tool chain closes first so later calls open a new one below the notice, and the outline and flight counts stay right. An already-read notice mid-run draws nothing. A live notice always arrives inside a run, so it folds in. A replayed notice (a rebuilt transcript) opens its own headerless turn.
- **A finished shell job's wake is one dim line.** The wake prompt started a run but drew as a raw user prompt with a `›` header. It now opens a headerless turn with one dim row, ` ● shell jobs finished`, aligned like a background notice. It stays out of the prompt history.

### Fixed: a background run's notice no longer repeats its answer (2026-12-20)
- **A notice whose answer AgentOutput already showed draws nothing.** The AgentOutput row above holds the result, so the notice was a duplicate. Its turn still opens, so the outline and the turn's landing are unchanged. A notice with an answer, and a failed or cancelled one, draw as before.
- **The notice lines up with the tool rows.** Its `●` sits one column in, under the tool rows' mark, and its opened rows (the Markdown answer and the model line) start at column 4, the column a tool body uses.

## [1.0.20] - 2026-12-20

### Fixed: a finished background run shows once in the transcript (2026-12-20)
- **A background subagent's result no longer draws twice.** It was a `› ●` header with the raw result text, then the notice row. Now it is the notice alone: one line, collapsed by default (`● explore#1  Scout perf · 5m20s · deepseek-v4.1-flash`). Opened (click, Enter or `ctrl+x o`), it shows the subagent's full answer rendered as Markdown, then its model line. The text the model receives is unchanged.

## [1.0.19] - 2026-12-18

### Changed: subscription model lists match Claude, Codex and Gemini CLI (2026-12-18)
- **Codex (ChatGPT plan):** adds `openai-codex/gpt-6.1-terra`, `gpt-6.2-astra`, `gpt-6.2-sol` and `gpt-6.3-astra`, and removes the 10 models that the Codex CLI and models.dev no longer list (`gpt-5.1`, `gpt-5.1-codex-max`, `gpt-5.1-codex-mini`, `gpt-5.2`, `gpt-5.2-codex`, `gpt-5.3-codex`, `gpt-5.3-codex-spark`, `gpt-5.4`, `gpt-5.4-mini`, `gpt-5.6`). `gpt-6.1-sol`, `gpt-6.1-terra` and `gpt-6.2-sol` get the 500K context that Codex gives them.
- **Gemini CLI (Cloud Code Assist):** adds `google-gemini-cli/gemini-3.1-flash-lite` (now GA) and `gemini-3.5-flash-lite`, and removes `gemini-3.1-flash-lite-preview` and `gemini-3.7-flash`, which Gemini CLI no longer offers.
- **Claude:** removes `anthropic/claude-sonnet-4-5`, retired by Anthropic on 2026-11-30. `claude-opus-4-5` stays until its retirement on 2027-01-22.

## [1.0.18] - 2026-12-18

### Changed: model catalog refresh and retired OpenCode models removed (2026-12-18)
- **New OpenCode Go models.** `opencode-go/muse-ember-1.1`, `opencode-go/subq-savant-1.4-free` and `opencode-go/deepseek-v4.1-flash-fast`, from the models.dev sync of 2026-12-18 (57 models added across providers, 27 price changes).
- **Retired OpenCode models are gone.** The 16 Go and 29 Zen models that models.dev marks as deprecated (Go answers them with "model deprecated") are removed and listed under `exclude` in `overrides.json`, among them `opencode-go/muse-spark-1.3-contributor`, `opencode-go/minimax-m2.7` and `opencode/kimi-k2.6`.
- **Zen's default model is now `opencode/kimi-k3`** (was `opencode/kimi-k2.6`, retired).
- **Muse Ember and SubQ Savant send valid reasoning efforts.** Neither accepts `none`, so Off is not offered for them; Savant offers low, high and max (xhigh).
- **Dependencies:** the cargo minor/patch group, process-wrap 11, jsonschema 0.66, fancy-regex 0.21, windows-sys 0.61 and sccache-action 0.0.11.

## [1.0.17] - 2026-12-17

### Fixed: subagents get a final summary at their token limit (2026-12-17)
- **A subagent that hits its token limit still reports.** At 80% it is asked to wrap up, as before. A turn that jumps from below 80% past 100% now gets the limit steer too; before, it was stopped with no steer and an empty report. At 100% the run is asked for its summary with no more tool calls, and is stopped only two turns after the turn that crossed the limit, so the model can answer. A run that ends on its own in that time keeps its final text. While the token limit speaks (its steer turn and the grace turns), the repeated-call check stays quiet, so the model gets one instruction.

### Fixed: context GC keeps the prompt cache (2026-12-17)
- **Context GC no longer rewrites earlier tool results on every call.** Stubs land in batches when context pressure crosses 60% or 80%, or drops after a compaction, and their text is fixed from then on. Between those points the earlier messages are sent unchanged, so the provider's prompt cache stays valid. Subagents were hitting their token limit through cache rewrites. Below 60% context, superseded reads stay in context (Edit still fails on stale text). A provider that reuses tool call ids (`call_0`) no longer gets a stub on the wrong result: each result is matched to its own call.

## [1.0.16] - 2026-12-17

### Changed: app-server keeps each turn's plan (2026-12-17)
- **`thread/resume` replays the plans of earlier turns.** A client that resumes a thread gets one `turn/plan/updated` for each of the last 20 turns that set a plan with `TodoWrite`, oldest first, each with its own `turnId` (the id the turn has in `thread.turns`); a running turn's latest plan comes last. Before, only a running turn's plan was replayed, so an idle thread showed none. A later `TodoWrite` in the same turn still replaces that turn's plan. Plans are rebuilt from the saved session, so they survive a restart. The TUI is unchanged.

## [1.0.15] - 2026-12-15

### Fixed: app-server threads use `developerInstructions` (2026-12-15)
- **`thread/start` and `thread/resume` take `developerInstructions`.** The text is added to the thread's system prompt. Before, it was accepted and dropped, so the model never saw it. On `thread/resume` it replaces the thread's instructions between turns; a thread opened from disk has none until a resume gives them.

## [1.0.14] - 2026-12-15

### Added: "ask once" approval policy for app-server threads (2026-12-15)
- **`approvalPolicy: "on-first-request"`.** A thread asks as `on-request` does until the person accepts one request; after that it runs what the workspace's mode would ask about without asking again. A change to hoocode's own project config still asks, a decline does not count, and a reloaded thread starts asking again. hoomate uses it for "Ask once per task".

## [1.0.13] - 2026-12-14

### Added: app-server plan updates and result files (2026-12-13)
- **`turn/plan/updated`.** Each time the model updates its plan with `TodoWrite`, app-server clients get the whole list (`step`, and `status` of `pending`, `inProgress` or `completed`). A client that resumes a thread during a turn gets the latest plan.
- **`resultFile` items.** When a turn ends, it lists each file that `Write` or `Edit` changed, once, with its absolute path, a `kind` (`markdown`, `html`, `image`, `pdf`, `code`, `other`) and a `title` (a Markdown file's first heading, else its name). `thread/read` and `thread/resume` show them too. Files written by shell commands are not listed.

## [1.0.12] - 2026-12-13

### Added: app-server threads and tool items carry a run state (2026-12-13)
- **`state` on threads and tool items.** One word a client can show without working it out: `todo`, `running`, `waiting` (an approval or a question is open), `failed` (an error ended it), `stopped` (an interrupt or a declined approval) or `done`. Threads send it on `thread/start`, `thread/resume`, `thread/read` and every `thread/status/changed`; `thread/list` leaves it `null` for threads it has not loaded. The existing `status` fields are unchanged.

### Changed: one set of status marks (2026-12-13)
- **`◌` means waiting on you.** It joins `●` `◉` `○` `⊗` in the TUI glyph set.
- **Subagent results use the same marks.** A background run now reads `finished ●`, `failed ⊗` or `cancelled ⊗` (was `✓`, `✗`, `⊘`). Saved sessions with the old marks still show correctly.

## [1.0.11] - 2026-12-13

### Added: app-server threads take an approval policy and a sandbox (2026-12-13)
- **`approvalPolicy` and `sandbox` on `thread/start` and `thread/resume`.** `untrusted` asks before every tool that can act, even a read-only shell command; `never` asks nothing (a change to hoocode's own project config is still blocked); `on-request`, the default, keeps the workspace's mode. `read-only` blocks file writes and `workspace-write` keeps them inside the thread's folder; shell commands are not sandboxed. The thread's response reports the values it runs with, instead of fixed ones.

### Added: app-server clients can answer the model's questions (2026-12-13)
- **`AskUserQuestion` over app-server.** A client that sends `capabilities.requestUserInput: true` in `initialize` gets the model's questions as the `item/tool/requestUserInput` server request, with each question's options, the recommended one and whether a free answer is allowed. The turn waits for the answer, and the thread shows `waitingOnUserInput` meanwhile. Other clients see no change: the model is told there is no screen to ask on.

## [1.0.10] - 2026-12-13

### Added: app-server clients can register their own tools (2026-12-13)
- **`dynamicTools` on `thread/start` and `thread/resume`.** A client lists tools (`name`, `description`, `inputSchema`) that it runs itself. The model calls them like any other tool; each call reaches the client as the `item/tool/call` server request, and the turn waits for its `contentItems` and `success`. They are not gated, their items are `dynamicToolCall` with origin `client`, and an invalid or taken name rejects the request. Clients that send no `dynamicTools` see no change.

## [1.0.9] - 2026-12-11

### Fixed: `/update` and `hoocode update` (2026-12-11)
- **macOS: an update started as `hoo` now updates `hoocode`.** macOS names the link a binary was started through, so the update replaced the `hoo` link with a copy and left `hoocode` on the old release. The update now resolves links first, and a curl install's `hoo` copy left by an earlier update is linked back to `hoocode`.
- **pipx, uv and scoped npm installs update the right package.** The pip launcher passes its Python to the binary, so the update runs `pipx upgrade`, `uv tool upgrade` or that Python's pip; `@kolisachint/hoocode` installs update under that name.
- **`/update` restarts into the new version.** Once the release is installed and checked to start, the session restarts into it with the same flags and the same session, as soon as nothing is running (no turn, `!` command, background job or subagent, and nothing typed in the editor). Until then it says what it waits for. The update outcome now shows in the chat; before, only "Updating hoocode…" appeared. The startup check still only tells you a new version is out. `hoocode update` from the shell is unchanged: it installs and asks you to restart.
- **Safer swap.** The new binary is written under a per-process name, flushed to disk, and must report the new version before it replaces the old one. Package managers run with stdin closed (they can no longer read keys meant for the session) and stop after 10 minutes. A release whose files are still uploading says so, instead of "are you online?".

### Changed: subagent limits, handoff and reports (2026-12-11)
- **Subagents stop sooner when stuck.** The time limit is 60 minutes (was 4 hours; `subagentDeadlineMinutes`), and a run is asked to wrap up at 80% of it. A new token limit (`subagentTokenLimit`, default twice the token budget) counts the tokens a run generates and stops it at the limit. A run that repeats the same call with the same result is told, then asked for its summary, then stopped. A model-fallback retry no longer restarts the clock.
- **The main agent gets the whole report at once.** A background subagent's notification now carries its full report, so no `AgentOutput` call is needed. Reports over `subagentReportMaxTokens` (8000) are cut at a line break, and the full text is saved as `report.md` in the run's dispatch folder.
- **Subagent reports render as Markdown** when you open an Agent or AgentOutput row (headings, lists, code and emphasis), capped at 400 rows.

## [1.0.0] - 2026-12-03

### Changed: first stable release
- **hoocode is 1.0.0.** It is 0.2.57 with a new version number; nothing else changes. The sections below list what shipped between 0.2.0 and 0.2.57.

## [0.2.57] - 2026-11-30

Everything that shipped from 0.2.1 to 0.2.57.

### Added: `/update` installs the latest release (2026-11-30)
- **`/update` in a session and `hoocode update` in the shell now update instead of printing the command.** Curl and direct installs download the release archive for the platform, check it against the release's `SHA256SUMS` and atomically swap it over the running binary (the copy is run first, as `install.sh` does); npm, bun and pip installs reinstall through their own package manager. `--check` only reports whether an update is available. No Windows build ships yet, so there an update is still words, not bytes. The install-method detection also covers the pip launcher's cached binary.

### Added: detached sessions (2026-11-25)
- **`SessionSpawn`**: the model can hand work to a fresh session with its own context. You approve a brief (Goal, Decisions, Dead ends, Next step) and see what will run unattended (your `auto_allow`). The session runs on its own in this folder, outlives hoocode and returns nothing; the task panel's Detached tab shows it as running, parked, done or failed with `hoocode --session <path>`. A detached session cannot start another one, and stops itself after 200 turns or 4 hours.
- **Parked calls**: a call the detached session needs approval for stops the run. Opening the session asks: yes, no, or approve and detach (`d`). A call whose file changed in between is not run, and the model is told.
- **One writer per session**: a session another process writes opens read-only in the TUI (follow view; `ctrl+c` interrupts the writer) and is refused in print, json and rpc mode.

### Added: automatic session names (2026-11-25)
- After its first run and after each compaction, the cheapest model you scoped for the session's provider names the session; it keeps the name unless the goal changed. Print and json runs name once at the end. A `/name` name is never replaced. Turn it off with `"autoNameSessions": false`.

### Added: Shell gets each helper's binary (2026-11-21)
- **Shell sees `HOOCODE_HELPER_BIN_<PLUGIN>`** next to `HOOCODE_HELPER_SOCKET_<PLUGIN>` for every started helper: the resolved executable the helper was started from (`binaryPath`, the download, or the mcp.json command). The helper binary is not on `PATH`, so a plugin's skill runs its CLI fallback as `"$HOOCODE_HELPER_BIN_<PLUGIN>" cli <args>`. Subagents learn it on their first shared tool call, through `EnsureHelper`.

### Added: native helper plugins (tier C) (2026-11-20)
- **A plugin can ship a native helper**: a per-platform binary the plugin names as a stdio server in its `mcp.json` and describes in `extensions."dev.hoocode".native` (`server`, `shared`, `binaries`, `tools`). Its tools appear under the names the plugin declares, with no prefix, and with origin `plugin`, so `plugin:<plugin>` selectors match them. A bad `native` block turns the native part off with a diagnostic; the rest of the plugin loads.
- **One helper process per session, started on first use.** It speaks MCP Streamable HTTP over a Unix socket (`http://localhost/mcp`). Each agent (root and subagents) gets its own token; every call carries its identity, and a subagent reaches a shared helper through its parent (`EnsureHelper`). After 5 restarts in 3 minutes the tools report `<plugin> helper is down: <reason>` until the session ends.
- **`nativeHelpers.<plugin>.binaryPath` in settings** uses an installed binary (absolute path only) instead of the download. Downloads go to `~/.hoocode/plugin-bin/<plugin>/<version>/`, checksum verified before install.
- **Each declared tool carries a permission hint**: `read` runs without asking, `act` asks like an edit, `dangerous` always asks unless `auto_allow` names the tool. Subagents get a helper's tools only when the plugin marks it shared; other helpers and plain MCP plugin servers are root-only.
- Windows is not shipped: a Unix-socket helper off Unix is a clear error.

### Fixed: installs record the plugin manifest's version (2026-11-22)
- `hoocode install` (and `/plugin install`, the model's install tool, and `plugin update`)
  record the installed plugin's own `plugin.json` version in `plugin-installs.json` and in the
  `Installed ...` message, falling back to the marketplace listing's version only when the
  manifest has none. Before, the record and message used the listing version, which can be stale
  when the entry is a floating git source (`ref: main`, as with `hoo-browser@hoo-plugins`).
  When they differ, the install message carries a warning naming both versions.

### Fixed: MCP tool names never contain `___` (2026-11-19)
- A server or tool name's leading and trailing `_` are dropped from its model-facing name. A
  name that is only `_` is refused, as an empty one is. Before, `a_` + `b` and `a` + `_b` gave
  `mcp__a___b`, which is not the `mcp__<server>__<tool>` shape. Now both give `mcp__a__b`, and the
  collision check keeps one of them.

### Fixed: plugin network access is the WebFetch category (2026-11-19)
- The design doc and the user docs said a plugin's network access was covered by `plugin:<p>`.
  It is the `WebFetch` permission category for every plugin. A mode whose `enabled_tools` lists
  the plugin but not `WebFetch` runs the plugin's call and blocks its network request. Add
  `WebFetch` to `enabled_tools` (and to `auto_allow` to skip the prompt) to allow it.

### Fixed: a plugin tool cannot take the MCP name prefix (2026-11-19)
- A plugin's WASM tool named `mcp__<x>` (any case) is not loaded, with a diagnostic. The
  `mcp__` prefix is the MCP tools' own, so such a tool could pass as an MCP tool.

### Fixed: tool name collisions are case-insensitive (2026-11-19)
- A plugin tool whose name differs from a taken name only in case (`read` next to the built-in
  `Read`, or `Foo` and `foo` from two plugin tools) is not loaded. Selectors match names
  case-insensitively, so such a tool was reachable under the built-in's rules before.

### Changed: subagents never run or expose plugin MCP servers (2026-11-19)
- A plugin selector (`plugin:*`, `plugin:<p>`) no longer takes an MCP tool. A subagent runs
  no plugin MCP server and exposes no plugin MCP tool, so general-purpose subagents (`plugin:*`)
  start no MCP. Plugin WASM tools are unchanged. A main session with `--tools plugin:<p>` starts
  no plugin MCP server either: name `plugin:<p>/<Tool>` only for WASM tools, or `mcp:` selectors.

### Fixed: old tool names are refused, and unmatched deny entries are reported (2026-11-19)
- A tool list or deny list entry that is an old tool name (`ext_*`, or `mcp_*` without the second
  underscore) is refused: `--tools`, `--disallowed-tools`, `denied_tools`, `auto_allow`,
  `enabled_tools` and agent `tools`/`disallowedTools`. It matched no tool, so a deny with it
  denied nothing silently. The message names the new form to use.
- A `--disallowed-tools` name that matches no tool warns at start, as a `--tools` name does. An
  `mcp__` name is not checked (its server may not be up yet).

### Changed: app-server tool items carry origin and render (2026-11-19)
- The tool items of `hoocode app-server` (`commandExecution`, `fileChange`, `dynamicToolCall`)
  have two new fields, written only when present: `origin` (the tool's origin, as the JSON
  event gives it) and `render` (the plugin's renderer hint). Existing fields are unchanged.
- A plugin or MCP tool is a `dynamicToolCall` whatever its name. A plugin tool named `Shell`,
  `Edit` or `Write` was a `commandExecution` or `fileChange` item before, and its approval
  request took the built-in's shape.

### Changed: agent tool names are kept, not dropped (2026-11-19)
- An agent's `tools` and `disallowedTools` keep a bare name with no Claude alias (`tools: Lookup`,
  a plugin tool's model-facing name) as a name selector. It matches case-insensitively. Before,
  it was dropped with a warning. Claude Code names with an alias (`Bash`, `Grep`) map as before.
- A `--tools` name that matches no tool in the session is ignored with a warning at start, not
  a rejection. This covers subagents, whose `tools` come from the agent definition. Skills'
  `allowed-tools` still drop a name with no alias.

### Added: plugin and MCP tools in the transcript (2026-11-19)
- A plugin or MCP tool's row shows where it comes from: its name takes a new theme color
  (`toolExternal`), and the plugin name or `mcp:<server>` follows it dimmed. Built-in rows
  are unchanged. Every built-in theme sets the color. A custom theme without it shows these
  names in the tool name color.
- A plugin picks its tool's renderer in `plugin.json` with
  `extensions."dev.hoocode".tools.<Name>.render`: `web-fetch` or `web-search`. An absent or
  unknown id gives the generic row. A hint for a tool the plugin does not declare is ignored,
  with a warning.
- The JSON `tool_execution_start` event has a `render` field, written only when a plugin tool
  has a hint.
- A subagent's own plugin or MCP calls, listed under its Agent row, take the same origin label
  and colour as top-level rows.

### Changed: web tool rows draw by the plugin's hint, not by the tool name (2026-11-19)
- `WebFetch` and `WebSearch` no longer get the web renderer by name. A tool with those names
  draws the web renderer only when its plugin declares the matching `render` hint. The
  webtools plugin's own release declares it. Until that release is installed, its rows draw
  generically.

### Changed (breaking): tool names and origin (2026-11-19)
- **Plugin tools keep the name the plugin declares, with no prefix.** A plugin's WASM tool
  was `ext_<plugin>_<tool>`; it is now its own name, such as `WebFetch`. The name must match
  `^[A-Za-z][A-Za-z0-9_-]{0,63}$`, or the tool is not loaded and the session says why.
- **MCP tools are `mcp__<server>__<tool>`** (was `mcp_<server>_<tool>`), for example
  `mcp__github__create_issue`. Characters outside `[A-Za-z0-9_-]` become `_`.
- **The webtools plugin's tools are `WebFetch` and `WebSearch`** in the plugin's own
  release. Until that release is installed, the installed plugin still offers `fetch` and
  `search`.
- **Old names are removed, with no aliases.** `ext_*`, `mcp_*`, `ext_webtools_fetch` and
  `ext_webtools_search` match nothing. Update agent definitions, `--tools` and
  `--disallowed-tools`, and any permission rule that names them.
- **Selectors** match a tool's origin: `plugin:<plugin>`, `plugin:<plugin>/<Tool>`, `plugin:*`,
  `mcp:<server>`, `mcp:<server>/<tool>` and `mcp:*`. `--tools` and `--disallowed-tools` take
  them, with names. The old `ext_*` wildcard is replaced by `plugin:*`.
- **A name is never replaced silently.** A plugin or MCP tool that has a built-in's name is not
  loaded. Two plugin or MCP tools with one name: the first loaded is used and the other is
  skipped, with a diagnostic that names both origins (for example `mcp github (plugin docs)`).
- **The JSON `tool_execution_start` event has an `origin` field**: `{"kind": "builtIn"}`,
  `{"kind": "plugin", "plugin": ..., "tool": ...}` or `{"kind": "mcp", "server": ..., "tool": ...,
  "plugin": ...}`, or `null` when the session has no tool of that name.
- **Permission rules take selectors.** `auto_allow`, `denied_tools` and `enabled_tools` match a
  tool by name and origin, with the selector forms of `--tools`. The gate reads the origin
  from the call, never from the name, so a plugin tool named `Shell` or `Write` is not held to
  the built-in's rules, and an MCP tool is gated as one by origin in rpc.
- **A plugin's `WebFetch` tool is no longer prompted twice.** Its own call is not asked; its
  network request is asked once per site as the built-in `WebFetch` permission category. `WebSearch`
  is no longer a built-in name in the gate list.
- **Malformed selectors fail closed.** A bad `--tools` or `--disallowed-tools` entry is a CLI
  error. A bad agent `tools` or `disallowedTools` entry rejects the agent definition. A bad entry
  in a permission rule list stops hoocode from starting, naming the mode and the entry. A bad
  `denied_tools` also blocks every call in its mode, and an unreadable `auto_allow` allows nothing.
- **Subagent clearance requests carry the tool's origin.** A request without a readable origin
  is denied, not judged by its name.
- **Rules match names case-insensitively.** `denied_tools: ["shell"]` now denies `Shell`, as
  `--tools` already did.

### Fixed: `/reload` and plugin settings (2026-11-18)
- **`/reload` now applies changed `pluginConfig` settings to plugin tools.** Before, a plugin's WASM tools kept the settings they were built with until hoocode restarted, so for example a new `pluginConfig.webtools.searchProvider` was ignored after `/reload`. Plugin MCP servers keep running unless their own server list changed.

### Fixed: plugin log noise in print mode (2026-11-18)
- **A plugin's trace, debug and print output no longer goes to stderr.** `[wasm <plugin>] debug ...` lines appeared for every plugin call. They now go to the debug log (`~/.hoocode/hoocode-debug.log`) only with `HOOCODE_DEBUG_AGENT_LOG=1`. In the TUI these debug lines no longer reach the debug log unless `HOOCODE_DEBUG_AGENT_LOG=1` is set. Plugin info, warn and error lines, guest stderr (such as a panic message), and refusal reasons, still print as before.

### Fixed: plugin HTTPS behind TLS-intercepting proxies (2026-11-18)
- **Plugin HTTPS trusts hoocode's CA set** (`--ca-cert`, `HOOCODE_CA_CERT`, `NODE_EXTRA_CA_CERTS`, `--use-system-ca`). A plugin's HTTPS request now works behind a transparent TLS-intercepting proxy whose CA is given this way. Verification stays on. Plugins do not use `HTTPS_PROXY` yet: they connect directly to the checked address.

### Added: plugin WASM tools and the webtools plugin (2026-11-18)
- **Plugins can ship a WASM component** at `dev.hoocode/extension.wasm` (WIT world `hoocode:extension@0.1.0`, in `wit/`). Its tools appear as `ext_<plugin>_<tool>` in the main session and in subagents. A component runs in-process with a 30 s and 64 MB limit per call; Esc stops it. Its network requests ask permission as WebFetch (once per tool call), and requests to private, loopback and link-local addresses are refused. Settings for a plugin go under `pluginConfig.<plugin>.<key>`. Components are compiled once into `~/.hoocode/cache/wasm` (safe to delete).
- **Web fetch and search are the webtools plugin:** `/plugin install webtools@hoo-plugins`. The `hoo-plugins` marketplace is built in and trusted. Search settings move to `pluginConfig.webtools.*` (`searchProvider`, `braveApiKey`, `tavilyApiKey`, `searxngUrl`, `searxngApiKey`, `searchFallback`).
- **Plugin tools appear right after `/plugin install`, `remove`, `update` and `trust`,** with no `/reload`.
- **Agent tool lists accept `ext_*`** (every plugin WASM tool). The built-in general-purpose agent has it. Agent definitions that name `WebFetch` or `WebSearch` get `ext_webtools_fetch` and `ext_webtools_search`.

### Removed: built-in web settings and Claude plugin agents (2026-11-18)
- **`--enable-webtools`, `enableWebTools` and the `webtools.*` settings are gone.** Old settings files still load; the keys are ignored. Install the webtools plugin instead.
- **A Claude plugin's `agents/` folder is no longer loaded;** `/plugin list` reports it as skipped, like hooks and commands.
- **A plugin skill's `allowed-tools` is ignored, with a warning.** The approval record for it is removed.
- **Copilot (`.github/plugin/plugin.json`, `.github/copilot-plugin.json`) and `.agents-plugin/` plugin layouts are no longer recognised.**

### Changed: Rust 1.95 or newer to build from source (2026-11-18)
- The minimum Rust version is 1.95 (was 1.88). The repository pins 1.100.0 for development.

### Changed: settings sub-panes, provider in model pickers, clearer panes (2026-11-12)
- **Every `/settings` sub-pane looks like `/settings`.** The category lists, Tools, Tool output, Flags, Warnings, Thinking level and the flag editor now share its title chip, spacing, selection and hint row. Thinking level shows each level in the list and its description in the detail column. Keys are unchanged.
- **`/model` and scoped-models rows show the provider after the model id,** so the same model from two providers reads as two rows.
- **Panes stand out from the terminal in the default dark and light themes.** The task panel, pickers and dialogs are lighter in `dark` (`pane` `#1e1e2a` → `#303043`) and darker in `light` (`pane` `#e8e8f0` → `#dfdfea`). The selection and text tokens moved with them to keep contrast. The text and status tokens (`gray`, `dimGray`, `darkGray`, `red`, `blue` in `dark`; `mediumGray`, `dimGray`, `green`, `red`, `amber` in `light`), the syntax colours, the agent colours, and in `dark` `mcp`, `mdLink`, `customMessageLabel`, `you` and `vio` moved to hold 4.5:1 contrast. Custom themes are unchanged: a theme keeps its own pane colours, or its `selectedBg` where it sets none.

### Fixed: ChatGPT subscription requests no longer crash (2026-11-12)
- **Every `openai-codex` request failed in 0.2.41** with "Could not automatically determine the process-level CryptoProvider". The binary carries two rustls crypto backends, so the WebSocket connect could not pick one. It now uses `ring`, as the HTTP client does.
- **Claude subscription requests send Claude Code 2.1.322.** Anthropic rejected Claude Fable 5.2 for the old pin (2.1.280) with `claude_code_version_too_old`.

### Added: Claude Fable 5.2, Gemini 4 Carbon and GPT-6.1 Sol (2026-11-12)
- **models.dev sync:** Claude Fable 5.2 (Anthropic, Copilot, OpenCode, OpenRouter, Vercel, with `xhigh`) and Gemini 4 Carbon (Google, Vertex, Copilot, OpenCode, OpenRouter, Vercel), 21 models in all, and 3 price updates.
- **By hand:** `openai-codex/gpt-6.1-sol` and `opencode-go/gemini-4-argon`. Which ChatGPT models work depends on the plan: the Go plan allows only `gpt-6-luna`, `gpt-5.6-luna` and `gpt-5.6-terra`.
- **Gemini 4 thinking works.** Gemini 4 rejects a thinking budget and the `MINIMAL` level, so hoocode sends `LOW`, `MEDIUM` or `HIGH` (Google, Vertex, Gemini CLI). Gemini 4 cannot turn thinking off, so `off` is not offered for it.
- **OpenCode Go's Gemini route gets `x-opencode-session`,** which it requires.

### Changed: the TUI follows the design (2026-11-12)
- **Every block opens and closes the same way.** A click, `enter` or `ctrl+x o` toggles any block, not only tool rows, and each block shows an open or closed indicator. The startup listing has a `Resources` header.
- **The permission card, the interrupted-run row, settings and scoped models take rebound keys** from `keybindings.json`. The action ids are `app.permission.edit`, `app.permission.pick1` to `app.permission.pick3`, `app.dialog.yes`, `app.dialog.no` and `app.dialog.always` (permission card); `app.subagent.view` and `app.subagent.resume` (interrupted run); `app.settings.toggle` (settings); and `app.models.category` (scoped models).
- **Space types into a non-empty settings search.**
- **`/hotkeys` groups keys by where they act.**
- **The selected row is bold in every pane,** with no stray blank rows.
- **Yellow is only for what blocks you.** Other status uses the accent or ink.
- **Dialogs and notices follow the design.**
- **The `thinkingOff` to `thinkingXhigh` theme tokens are removed.** Old themes that set them still load.

### Fixed: failed tool rows show their reason (2026-11-12)
- **A failed tool row names its reason for every tool,** not only Shell: the first error line, or for a validation error the first problem as `path: message`.

### Added: open or close all tool rows (2026-11-11)
- **`ctrl+x o` opens every tool row, or closes them all when any is open.** Old rows that have released their output are skipped, and the status line says how many.
- **A user page for subscription logins** (`docs/user/login.md`): the providers, the Google client variables, `ANTHROPIC_OAUTH_TOKEN`, the callback ports and what to do when one is taken.
- **Every dialog and notice is pinned by a golden** in dark, light and monochrome.

### Fixed: logins and command-line errors (2026-11-11)
- **A rejected login token fails at once.** On the ChatGPT and Gemini paths a 401 or 403 was retried for about 7 seconds. The ChatGPT error now names the status: `ChatGPT API error (401): …`.
- **The ChatGPT login says when port 1455 is taken** and asks you to paste the code or the redirect URL.
- **An unknown option points at the help:** `Error: Unknown option: --x`, then `Run `hoocode --help` for usage.` `hoocode app-server` words it the same way. (#107)
- **`hoocode update --help` and `hoocode config --help` print a usage.** `config --help` no longer opens the picker. An unknown argument to either is an error with exit code 2. (#153, #154)
- **Plugin commands say what is missing:** `install needs a plugin name`. (#157)
- **`scripts/install.sh --prefix` with no value is a usage error,** and the script has `--help`. (#106)
- **The `HOOCODE_*` environment variables are on the configuration page.** (#155)
- **Live tests fail when run without a credential,** so `--ignored` no longer reports a pass that tested nothing.

### Changed: dependencies and model catalog (2026-11-11)
- sha2 0.11, jsonwebtoken 11, jsonschema 0.60, and the minor and patch group (ignore, rmcp, signal-hook, unicode-width, uuid). The model catalog has 33 more models.

### Fixed: letters always type at the prompt (2026-11-11)
- **A letter typed after scrolling back is no longer lost.** With the transcript scrolled back and the prompt empty, `j`, `k`, `q`, `[`, `]`, `{`, `}` and `/` were taken as pager keys, so "jump" became "ump" and `/model` opened a transcript search. Every typed character now goes to the prompt. The transcript letters act only while a tool row is focused: `ctrl+x u` focuses the newest one, and the `›` gutter shows it. Arrows, PgUp, PgDn, Home, End and Esc work as before.
- **A click and `enter` open and close the same row the same way.** A click moves the keyboard focus only when a row is already focused, so the mouse never takes the keyboard from the prompt. `q`, or any letter that is not a transcript key, clears the focus and goes back to live.
- **The scrolled-back hint names the way in:** `ctrl+x u focus · esc live`, and with a row focused `enter open · y copy · { } move · esc clear`.
- **Typing while the task panel has the keyboard goes to the prompt** instead of being dropped.

### Changed: task panel (2026-11-11)
- **The tab strip says how to change tab:** `ctrl+x l next tab · ctrl+x g hide`. A new tip explains the tabs.
- **Tips sit in the task pane.** When the task panel is shown, a tip is drawn on the pane's colour as its last rows, not as a separate stripe above the prompt.
- **Running subagent rows are accent, not yellow.** Yellow is for the thing that blocks you.

### Fixed: stage-2 design sweep (2026-11-08)
- **Rendered rows use the glyph set only.** The ask-options breadcrumb, the working-directory line, the new-session line and the debug-log line read `●` now; the status working `◉` is accent (never yellow for non-blocking) and status warnings read ink. The quit card's `k`/`l` come from the keymap (`app.quit.stop-jobs`, `app.quit.leave-running`, a new Quit family), so a rebound key shows its new name.
- **Stale scene copy follows the row grammar.** The attach scenario waits read `› … · esc back`; the linked-run asserts read the type-first rows (`◉ explore  scan the repo  34s`); the tree summarizer draws no pulse — compaction keeps the only spinner (UI-4 closed); `/name` and status facts join with `·`. UI-9 closed: no stale binding claims in the user or map pages.

### Added: OSC 7501 program-status reports (2026-11-08)
- **Any terminal now sees what hoocode is doing.** Alongside the Herdr CLI reports, the interactive mode emits OSC 7501 program-status sequences on stdout (`state=working|idle|blocked|done|error`, `app=hoocode`, a `kind` of `permission`/`question`/`auth` while blocked, `state=clear` on quit), so session pickers, tab headers and scripts can read the state instead of guessing from the title. Root record only, off on `TERM=dumb`; the Herdr reports themselves are unchanged.

### Removed: focus-keys one-time notice (2026-11-08)
- **Focusing a tool block no longer shows the one-time key notice.** The pinned hint row (`enter open · y copy · esc clear`) already teaches the keys, so the prose notice and its per-version state key are gone.

### Fixed: transcript top/bottom move to Home/End (2026-11-08)
- **Bare `g` and `G` no longer teleport the transcript.** They typed nothing anywhere: pinned with an empty prompt, `g` jumped to the top and `G` back to live, eating the letter. `app.scroll.top` is now `Home` and `app.scroll.bottom` is `End`, so no typed letter ever moves the view. Bind `g`/`G` back in `keybindings.json` for the vim keys.

### Fixed: Agent child rows read as header rows (2026-11-08)
- **A subagent's own calls read as one cut row each.** They wrapped and read all red; now the target shortens first, then a failed call's reason cuts at a word or drops, and red stays on `⊗` (plus `exit N` when a Shell call fails with no output). Success children read `   ● Read path`, failed ones `   ⊗ Grep pattern  reason` with the reason dim.

### Changed: session surfaces read as transcript facts (2026-11-08)
- **`/info` is one flat list.** The `Session Info`, `Messages`, `Tokens` and `Cost` titles are gone; every row is a dim label with its value, and the full session-file path still shows.
- **`/name` reads as a fact** (`Session name (auto)  ember-mesa · /name <name>`).
- **`/import` usage and empty `/copy` results are dim transcript rows** (`Usage: /import <path.jsonl>`, `nothing to copy yet`) instead of red errors.

### Changed: quieter startup notices (2026-11-08)
- **Persistent state lives in the status line.** Extra-usage and skip-permissions are dim status rows (no timeout); skill/prompt/theme conflicts collapse to one dim row with details behind the toggle. No more yellow chat blocks for non-blocking info.
- **One startup voice.** Dead tip entries are gone, the changelog starts as one line, and the update notice follows the 3 s info rule.

### Changed: quieter errors, truer hints (2026-11-08)
- **Red only on `⊗` and `exit N`.** The turn-end `failed` word, the `N failed call(s)` count, the failed Model error text and the error blocks are all dim now; the glyph (and `exit N`) keeps the red. Error rows read as dim band rows (at most 3) with the error and what to do about it. The failed Model block keeps every fact (`gave up · 6 attempts · 6.2s`) with the key that sends again.
- **Hint rows match the other panes.** The extension prompt reads `move · open · close`, like every other picker. Hint keys always come from the keymap, so a rebound key shows the new key.

### Changed: task-panel flight rows (2026-11-08)
- **Agent rows read type first.** A running subagent row is `◉ explore  Trace the auth flow  12s · muse · 3:12 left`: the type, then the title, then the facts. The live tool activity is gone, and the row carries the model's short scoped alias instead of the full `provider/id`.
- **Facts sit after the title.** Token counts, schedule firings, notes and `cancelled` follow the title after two spaces instead of pinning right. Narrow rows drop the deadline first, then the model, then the clock, and cut the title at a word boundary last.

### Changed: subagent-response nudge (2026-11-08)
- **A finished background subagent names its run.** The follow-up header reads `Background agent explore#4 (toolu_01Hx7) finished:` instead of `Background tool "Agent" (id toolu_01Hx7) finished:`, so the notice matches the run's handle. Old session files still read.
- **Notice heads use the glyph set.** A finish is a green `●`, a failure a red `⊗` with a dim reason, a cancel all dim; the `◦`, `✗` and `⊘` marks and the yellow `(partial)` are gone.
- **The attached-run header takes `›`, and a skill block is its bold name only.** `› explore · Find the footer code · running · esc back`. The `◆` mark is gone.

### Changed: selector rows finish the row grammar (2026-11-08)
- **Theme submenu rows read like the other pickers.** The Theme pane inside `/settings` draws `● dark  in use` (mark, bold name, dim fact) on the shared row grammar instead of a bare label; facts cut right-to-left at narrow widths.
- **The session delete confirm is dim, not red.** `Delete session?` reads as dim text with `enter confirm · esc cancel`, like the quit card; red stays for blocking errors.

### Changed: glance-first subagent nudge (2026-11-08)
- **A finished background subagent opens with its run.** The follow-up header is two lines: `› ● explore#4  audit the db layer · done · haiku-5-5`, then the machine line with the raw call id, the resume label and the pointer. The `Background agent … finished:` wrapper, the repeated verdict, the "Read the full result" narration, the still-running count and the full model slug are gone. Old headers still read.
- **Notice heads name the run's target.** `● explore#4  audit the db layer · 1m27s · haiku-5-5`: the mark carries a finish so no word reads there, a failure keeps a dim `failed`, a cancel reads all dim with `cancelled`. Narrow rows shorten the target at a word; the facts never drop.

### Fixed: duplicate parallel tool calls (2026-11-05)
- **Parallel tool calls keep their own arguments.** Proxies may deliver one call's completion after the next call started; the Responses stream reader applied every completion to the open call, so the first call's arguments leaked into the last call of a batch (`Read` rows appearing twice, `Shell` calls carrying a `Read`'s `path`). Argument assembly is now routed per call, and a replayed add reuses its row instead of pushing a second one.

### Changed: themes and keys (2026-11-05)
- **Themes.** `/theme` lists `auto` (follows the system light or dark setting), the built-ins and your themes in `~/.hoocode/themes/`, and saves the choice to the global settings. A project's own `theme` setting wins, and the picker says so. New built-ins: `high-contrast`, `dusk`, `paper`.
- **`"inherits": "<theme>"`** in a theme file takes the missing colours from another theme, so a custom theme can be a few lines. Reference copies of the built-ins and the schema are written to `~/.hoocode/themes/defaults/` on each upgrade.
- **A bad theme file or unknown name** shows a warning and keeps the last good theme. The theme on/off toggles in `hoocode config` and the unused `theme_paths` setting are gone (old settings files still load).
- **No Alt keys in the defaults. Ctrl+X is a leader key:** press it, then a letter (`m` model, `t` thinking, `e` external editor, `/` search the transcript, `?` all keys). A popup lists the leader keys after a short pause. Newline is Shift+Enter or Ctrl+X Enter.
- **Enter while a turn runs steers it.** Ctrl+X `f` queues a follow-up, and Up on an empty prompt takes the last queued message back. Ctrl+R searches past prompts.
- **Pickers, the tree and scroll mode use plain letters** (`j`/`k`, `g`/`G`, `q`, `?`). `/` starts typing a search. The approval card: `y` yes and `n` no answer at once, `a` selects always and Enter confirms.
- **`~/.hoocode/keybindings.json`** takes a grouped form with `leader` and per-context bindings as well as the old flat form. Alt keys you set there still work. New `hoocode keybindings --defaults`, `check` and `--read`. See the keybindings page.

### Changed: a plainer, calmer screen (2026-11-04)
- **Plain words everywhere.** The space words (SHIP, FUEL, CR, LANDED, HIT, CLEARANCE, HANGAR, mission, comms, satellites) are gone from the screen, help and notices. `scripts/ci/plain_words.sh` keeps them out.
- **No header, logo or frames.** The start screen is two text lines. The prompt is one row (` › `). Under it a status line shows the view, session, model, context use, cost and what hoocode is doing now (`◉ working`, the last turn's result, `not signed in  /login`). Scroll and search position show there too.
- **Transcript** reads as: your message on a band, one dim line of thinking, one row per tool call (`● Edit src/wrap.rs  +4 −1`), then the answer. Step numbers, rails and "Took" lines are gone; only a failed or stopped turn gets an end line.
- **`outline` view** (the old `radar`, which still works as a setting value) shows one recap row per turn (` ● Read x · Edit y`). `alt+o` cycles outline, peek and full.
- **Dialogs are panes** that take the prompt's place: a title chip, rows, a filter row and a hint row, with a detail column beside the list at 100 columns or more. With `NO_COLOR` they get light borders instead.
- **Permission asks** `Allow Shell?` with `$ command` and an `access:` line when the call writes, uses the network or pipes. Keys: `1` yes, `2` always for that program this session, `3` no and say why, `e` edit first. Questions use numbered options and `esc` skips (the agent says which default it uses).
- **Notices** no longer pop up: a short one takes the left of the status line for a few seconds, a longer one is a dim row above the prompt.
- **First run** opens the Log in pane by itself when no provider works. Esc leaves `not signed in  /login` in the status line.
- **Themes** are `dark` and `light`, and `auto` follows the terminal background and re-checks when it changes. The other built-in themes and their old names are removed; an unknown saved theme falls back to `auto`.
- **Completion menus** (`/` commands, `@` files) use the same pane look.

### Removed: screen chrome (2026-11-04)
- The `/chrome` and `/color` commands and the `alt+z` key.
- The HUD, wordmark and starfield, session chip, toast float and the two-row footers.

### Added: defaults for a first run (2026-11-02)
- **`~/.hoocode/hoo-config.json` is written on first run** with the shipped mode rules: ask and debug block Edit and Write, plan writes only under `.hoocode/` without asking, build allows everything with the usual approvals. A mode key your file leaves out takes the shipped value.
- **Read-only shell commands run without asking, in every mode** (`safe_shell`, on by default): `ls`, `cat`, `head`, `grep`, `rg`, `git status`/`diff`/`log`/`show` and similar, alone or joined by pipes and `&&`. A file redirect, `$(…)`, or any other program asks as before.
- **`--skip-permissions`** (or `HOOCODE_SKIP_PERMISSIONS=1`, or `"skip_permissions": true` in the global `hoo-config.json`) runs every tool without asking; the mode rules still apply and the header shows SKIP PERMISSIONS. Subagents of such a session inherit it.
- **`hoocode --help`, the README, the install docs and the installer's closing message explain modes, approvals and `--skip-permissions`** up front.
- **Shift+Tab cycles the agent mode** (ask → plan → build → debug). Thinking level stays on Alt+T.
- **A project cannot loosen your approvals.** A project's `.hoocode/hoo-config.json` no longer adds to `auto_allow` or widens your `allowed_write_paths`, and a write to `.hoocode/*.json` (hoocode's own project config) always asks, in every mode and with `--skip-permissions`. A plan-mode write that a symlink would send out of `.hoocode/` is blocked.
- `/mode` shows in the first rows of the `/` menu, right after `/model`.

### Fixed: first-run rough edges (2026-11-02)
- The "no model selected" message no longer points at doc files that are not installed; it names `/login`, the API key variables and the online docs.
- A default start no longer warns that the semantic search index is unavailable; the notice shows only when you turn the index on.
- An allowed write path no longer matches a path that climbs out of it with `..`, and `>&file` / `>|` redirects no longer count as harmless for an Always-approved program.
- `--skip-permissions` now shows SKIP PERMISSIONS in the header from the first frame (it only appeared after a reload), with a line in the chat at startup.
- A Write or Edit blocked by a mode rule or denied no longer counts as "Edited" in the turn's summary.
- The install script creates the shell rc file when a fresh account has none (for the login shell: `.bashrc`, `.zshrc`, fish `config.fish`, else `.profile`), so `hoocode` is on `PATH` in the next terminal instead of a warning to add it by hand.
- **A first start with no model shows a "Sign in to start" transmission** pointing at `/login` and the API key variables, instead of failing only after the first message.
- The OpenCode Muse models (`muse-spark-*`, `muse-wonder-1.0` on `opencode` and `opencode-go`) no longer fail with thinking off: hoocode sends no reasoning effort instead of `none`, which they reject.
- **A default model your account cannot use no longer stops the first message.** When hoocode picked the model itself (no `--model` or `--models`, no saved default) and the provider refuses it (402, 403 other than a content refusal, 404, 410, a model it calls unavailable or deprecated, or a free tier used up for hours), it switches to the next provider default you have a key for, says so (`opencode/kimi-k2.6 is not available on this account (...). Switched to opencode-go/kimi-k3`), continues the turn, and saves the model that answered as your default. One OpenCode key serves both `opencode` (Zen) and `opencode-go` (Go), with different access. A model you chose is never switched. JSON and RPC clients see a `model_fallback` event.

### Removed: migration and old-format readers (2026-11-02)
- **hoocode is a new product, so nothing converts older data.** Gone: the one-time merge of the pre-1.2 (old product name) home and project folders into `~/.hoocode`, the `hoocode migrate` command, the v1/v2 session upgrade (a session file that is not the current version no longer loads), the settings key migrations (`queueMode`, `enableEmbsearchTools`, `websockets`, old `skills`, `retry.maxDelayMs`, `enabledModels`/`modelCategories` to `scopedModels`, `toolOutputDisplay` and `bare` values), the keybinding id renames, the `.hoocode/scheduled_tasks.json` fallback and owner-less scheduled tasks, and the `.hoocode/plan.md` plan fallback. Old values fall back to defaults.

### Fixed: the TUI froze after an interactive shell command (2026-11-01)
- **A command can no longer take over hoocode's terminal.** `Shell` commands, background jobs and subagent processes now run in a session of their own, with no controlling terminal. Before, an interactive program in a command (for example `zsh -i -c '…'`) made itself the terminal's foreground job, and the next key you pressed stopped hoocode ("suspended (tty input)"). Such a command now runs without a terminal, so a program that needs one fails instead of freezing hoocode.
- **The other helpers hoocode starts run without a terminal too.** MCP stdio servers, harness and extension commands, and `!cmd` config values (such as an API key read by a command) get the same treatment. The external editor still gets the terminal, as before. A `!cmd` credential helper that asks for a password on `/dev/tty` now fails instead of prompting. Use one that prompts through a desktop dialog or `pinentry`, or that needs no prompt.
- **The TUI comes back whole after an outside stop.** When hoocode is stopped by something other than Ctrl+Z ("suspended (tty input)", or a `kill -TSTP`) and you resume it with `fg`, it now turns raw mode back on, pushes its Kitty keyboard flags again and redraws the screen. Before, the screen stayed stale and keys echoed as plain text. While hoocode is stopped, the shell can still show key-release codes such as `;9:3u`, because the stop leaves the Kitty flags on.

### Fixed: startup logo and attached views (2026-11-01)
- **The owl logo keeps its three rows in a narrow terminal.** The banner re-lays itself out on resize (a vertical split no longer wraps the star dots onto their own rows), the dots are placed for the fullscreen body's one-narrower width, and a dot that would land past a long working-directory row is skipped instead of wrapping.
- **The startup logo is hidden while a subagent run or a shell job's output is attached.** It used to stay above the attached transcript. It comes back once on Esc, and a session switch leaves one logo, not two.
- **COMMS LOST stays with the session while you read a run.** A run's failed attempts no longer light the main session's COMMS LOST, and a re-read of the run keeps the session's flag as it was.

### Fixed: scheduled prompts (2026-11-01)
- **A scheduled task now fires only in the session that created it.** Every task records its owner (`ownerPid`, and `ownerSessionId` for `/loop`). Another idle hoocode open in the same folder used to claim the fires and run them as if typed, while the creating session saw nothing. Now it leaves the task alone. A task whose owner has exited is adopted by the first session that finds it due, with a warning: `Adopted scheduled task <id> from an exited session.` A task with no owner (written before this release) is not adopted by an idle session. It does not fire until it is re-created: run `CronDelete`, then `CronCreate`. `CronList` shows such a task as `owner: none — written by an older hoocode; it will not fire.` **Tasks created before this release must be re-created to fire.**
- **The Cron tools exist only in the interactive TUI.** Print, json, rpc and subagent runs never tick the scheduler, so a `CronCreate` there was accepted and never ran. They no longer offer `CronCreate`, `CronList` or `CronDelete`.
- **A fired prompt says it was scheduled.** The message starts with `⏰ Scheduled task <id> (<cron>, recurring|once)`, so you and the model can see where it came from. A prompt that starts with `/` (a slash command or prompt template) is sent unchanged so it still expands; a status line `⏰ Scheduled task <id> (<cron>, recurring) fired: <prompt>` shows the fire instead.
- **`CronList` shows the state of each task.** Per task: id, cron, recurring or once, owner (this session, a pid, or none), how many times it fired, last fire, next fire, and the prompt.
- **Prompts that fire in the same minute all run, in order, and none is lost.** A prompt is now "in flight" from the moment it is started, not from when its turn begins. The scheduler claims nothing while one is in flight (a claim moves the task's last-run minute or deletes a one-shot, so a fire it could not send was lost), and fires wait in a backlog that sends one per free moment as a normal prompt. A slash or extension command in the backlog works and no longer strands the prompts after it. Before, a job wake, a `/loop auto` step or a typed message could start a second prompt in that gap, fail with "Agent is already processing a prompt", and settle the first prompt's turn as failed. Text typed in the gap is queued behind the prompt. A `/new` or `/resume` drops the backlog with the warning `N scheduled prompt(s) dropped by the session switch`.
- **A Schedule row keeps its next fire after a run.** It reads `done · next in 4m` (or `⚠ run failed · next in 4m`) where the time used to vanish.

### Fixed: background shell jobs (2026-11-01)
- **A finished background job wakes an idle agent.** In the interactive app, when a job started with `Shell` and `run_in_background` ends while the agent is idle, hoocode sends the model a prompt headed `[Notice from hoocode, not typed by the user]` with the job's notice, so it can act without you typing. Before, the notice waited for your next message. A job you or the model killed does not wake it. While a turn runs the notice still rides on the next model call, and each completion reaches the model once. Print and rpc modes are unchanged.
- **`ShellOutput` can wait.** `wait: true` blocks until the job has ended (`timeout_ms`, default 300000, at most 1800000) and then reads as usual; if the job is still running at the timeout, the output ends with `[still running after Ns; call again with wait: true or keep working]`. Esc ends the wait at once. The model is told to use it instead of running `sleep` in a foreground `Shell`, which blocked the whole session.
- **Wrong-tool ids give a clear error.** `ShellOutput` and `ShellKill` given a subagent handle (`explore#1`) say to use `AgentOutput`; `AgentOutput` given a `job-N` id says to use `ShellOutput` or `ShellKill`. An unknown job id lists the running jobs.
- **The tool list is accurate.** It read `ShellOutput: ShellOutput: read or stop a background shell job` (the same text for `ShellKill`). Each tool now has its own line, and `AgentOutput`'s names its handle form.
- **`Shell` tells the truth about the notice.** The start message said "A notice arrives when it finishes"; it now says it comes with the next model call, or as a new message when the agent is idle.
- **The job wake is a short generic prompt and loses nothing.** It no longer carries the notices or takes them: the model call it starts adds them, as for any call, and a wake that fails before a model call (no model, no key) leaves them for the next call. It is not your last prompt (an empty Enter after COMMS LOST does not send it again), does not clear COMMS LOST, and waits while you type, `/loop auto` runs, or a prompt starts. A failed wake is not retried until the notices are taken or a new job finishes.
- **`ShellOutput` with `wait` polls every 100 ms** (was 10 ms) for up to 30 minutes; Esc still ends it at once.

### Changed: dependencies (2026-10-31)
- rustls 0.23.46 (was 0.23.45), in the main build and in `fuzz/`.

### Fixed: thinking on Opus 5 (2026-10-31)
- **Thinking text shows again on Opus 4.8 and Opus 5.** hoocode now asks every model for summarized thinking. Before, these models defaulted to `omitted`, which returns empty thinking blocks. Set `"thinkingDisplay": "omitted"` to turn the text off.
- **`thinkingDisplay` accepts `summarised`** as well as `summarized`. Any other value is ignored with a warning in the transcript at startup, where before it was ignored silently. A bad `scopedModels` entry and a settings file that fails to load now get the same warning.
- **Radar hides thinking.** Peek and full show it; radar no longer draws a `✻` line for it, in or out of a mission.

### Changed: task panel tabs (2026-10-31)
- **The hint foot names only what Enter and `x` do on the picked row.** An agent run reads `enter open its log` (and `x cancel` while it runs), a shell job `enter open output` (and `x stop` while it runs), a Login row `enter log in`. A plan item or a schedule job shows only the moves and `esc back`. The old `enter jump to its steps · x drop` named keys that did nothing.
- **The Plan tab counts its items only.** `Plan 0/3` with two plan items and a nested run now reads `Plan 0/2`, as the title does.
- **Live tabs count what runs.** Agents, Shell, Schedule and MCP show `Agents 2 running` or `Shell 1 running` while work runs, else `done/total` (`Agents 3/3`). The shown tab stays in brackets.
- **A shell row has one status glyph.** The leading `⌁` is gone (`◉ sleep 60`); a running job keeps its satellite mark on the right (`⌁ sat job-1 · in orbit 4s`).
- **The `alt+l` help text lists the tab order Plan → Agents → Shell → Schedule → MCP**, and no longer says "skips empty tabs".

### Changed: background work (2026-10-31)
- **No blank rows above the prompt while a mission runs.** The silent working indicator drew two empty rows between the transcript (or the REWIND bar) and the comms frame; it now draws none.
- **A prompt sent while a background subagent or shell job runs is answered at once.** The agent used to sit idle until the background work finished, and the prompt showed `queued · sends after this step`. Now it starts a turn right away; the background result arrives later as before.
- **Background shell jobs are on by default in the TUI** (`enableBackgroundShell`, set it to `false` to turn them off). The model is told to run long commands (full test suites, release builds, servers) with `run_in_background` and keep working, and to keep subagents in the background unless its next step needs the answer. Print, json, rpc and app-server runs and subagents never get background shell jobs.

### Changed: task panel and prompt keys (2026-10-31)
- **The task panel is shown by default in peek and full**, as the FLIGHT PLAN console, and hidden in radar. **Ctrl+G shows or hides it** in any view; it no longer moves the keyboard.
- **The prompt keeps the keyboard.** Up on the prompt's first line moves into the panel; Up and Down pick a row, Down past the last row comes back, Left and Right change tabs, Enter attaches to a subagent run or shell job's output, Esc goes back.
- **Prompt history is Shift+Up / Shift+Down.** Plain Up and Down move the cursor (and into the panel). PgUp pins the transcript.
- **The full view opens the startup keys and the Skills, Agents, Commands and MCP lists**; peek and radar fold them. Skill rows read `/skill:<name>`.
- `/chrome compact` no longer shrinks the task panel to one line; the panel shows at most a few rows on a short terminal.
- The comms frame foot reads `radar`, like `peek` and `full`.

### Fixed: radar answer, HUD effort, clickable links (2026-10-31)
- **A click on a link opens it in the browser.** Markdown links and bare `http(s)://` URLs in the transcript open on a plain left click (press and release on the same cell). Only http, https and mailto open. `HOOCODE_MOUSE=0` still hands the mouse back to the terminal.
- **The radar view renders a mission's final answer as Markdown**, as peek and full do: headings, lists, code and emphasis are drawn instead of flattened to plain text, and links stay clickable.
- **The top bar shows the thinking level** after the model (`SHIP claude-opus-5-5 · medium`), for reasoning models. On a narrow screen the folder drops first.

### Fixed: subagent handles (2026-10-30)
- **Each background subagent is named from the moment it starts.** An Agent call's first answer is now `explore#2 ("audit the db layer") started in the background` with its handle, instead of the same `Started "Agent" in the background` for every call. The model could not tell two runs of one agent apart, took one for a duplicate, cancelled the wrong one and started it again.
- **`AgentOutput` lists every run with its handle and description**, including one dispatched a moment ago, and the finish, failure and cancel messages name the run the same way. A cancel says which run it stopped, and only says so once the run has stopped (warm subagents included); a cancel on a finished run says nothing was cancelled.
- **Cancelling a subagent stops the commands it started** (they run in process groups of their own and used to keep running).
- A call refused after its handle was given (an unknown agent, a bad model) reports `explore#1 (…) failed ✗` with the reason.
- **Handles are per session and survive `--resume`:** a resumed session continues after the handles it already used, and an old handle says it ran in an earlier process. `/new` and other sessions no longer list each other's runs.
- OpenAI-compatible providers: a tool call with no id, or an id another call in the same reply already used, gets an id of its own.

### Changed: radar view reads like peek and full (2026-10-30)
- **Each mission is grouped under its prompt.** Radar shows a `▲ Mn  prompt` header, one line per batch of tool calls (a batch ends at thinking), failed calls as nested `└ … HIT` rows, thinking as one dim `✻` line, the full answer, and an end row that always closes the mission: `● LANDED`, `⊗ DID NOT LAND` (with its reason), `⊘ ABORTED`, `◐ IN FLIGHT` or `◆ WAITING` (naming the approval it waits for, including a subagent's). Older finished missions fold to one summary line plus the answer. Peek and full are unchanged.

### Changed: smaller binary, quieter when idle (2026-10-30)
- **Release builds use thin LTO, one codegen unit and stripped symbols.** The Linux x86_64 binary went from 57.8 MiB to 34.9 MiB. Panic backtraces from release builds no longer carry function names.
- **Fewer idle wakeups.** An idle TUI wakes about 7 times a second instead of about 17: the perf sampler thread runs only with `--perf-log` (`/perf` reads once), the watchdog ticks every 250 ms, the git branch poll runs every second, and the UI loop waits up to 1 s when nothing is due.

### Added: releases from a tag (2026-10-24)
- **Pushing a `vX.Y.Z` tag releases it.** `release-tag.yml` checks the tag against the workspace version and that the commit is on `main`, runs the CI gates, creates the GitHub release and builds the same archives, `SHA256SUMS`, npm and PyPI packages as a labelled-PR release.

### Changed: smoother TUI in long sessions (2026-10-23)
- **Streamed text shows up as it arrives.** The screen used to wake on a timer (up to 250 ms), so replies and tool output appeared in bursts. Repaints asked for only by the agent are capped at about 60 a second, so typing stays responsive.
- **Frame cost no longer grows with the transcript.** Messages that have not changed keep their drawn lines between frames, and full-screen mode copies only the rows on screen. In a 200-turn session the median frame went from about 43 ms to about 12 ms.
- Streaming no longer copies the whole reply several times per token.
- **Provider events share the reply so far.** `AssistantMessageEvent::partial` is an `Arc<AssistantMessage>`; providers append in place while the agent loop keeps up, instead of copying the whole reply for every token (a 57 KB reply through the faux provider: 22 ms of provider and stream CPU down to 10 ms). The `message_update` JSON of `--mode json` and RPC is byte-identical.
- **Idle frames skip the walk over the transcript.** A frame in which no component changed no longer visits every message in the transcript. In a 200-turn session the median frame went from about 3.7 ms to about 2.8 ms.
- **No freeze when a long reply ends.** Drawing a finished reply of about 57 KB took 1.8 s on the UI thread (the Markdown lexer tried each block rule against the rest of the text); it now takes about 50 ms.

### Changed: install with `npm install -g hoocode` (2026-10-23)
- The unscoped `hoocode` package is the install name in the README, docs and the update notice. `@kolisachint/hoocode` is still published as an alias.
- The README carries the hoocode logo.

## [0.2.0] - 2026-10-22

The first release for people outside the project: plugins can be managed from the shell, `--help` describes only what this build does, and the repo has a README, contributing guide, security policy and templates written for new users and contributors.

### Added: plugin commands in the shell (2026-10-22)
- **`hoocode install <name[@marketplace]>`, `hoocode remove <name>` (or `uninstall`) and `hoocode list`** install, remove and list plugins without starting a session. `--scope user|project` picks where a plugin goes; user scope (`~/.agents/plugins`) is the default.
- **`hoocode plugin <command>`** runs every `/plugin` command from the shell: `marketplace add <source> [--trust]`, `marketplace list`, `marketplace refresh`, `update`, `trust`. `hoocode plugin --help` lists them. A running session picks up a change on `/reload`.
- These replace the old `install`/`remove`/`list` entries in `--help`, which only printed "not yet supported".

### Changed: `--help` lists only what works (2026-10-22)
- **Config directory:** `HOOCODE_CODING_AGENT_DIR` defaults to `~/.hoocode`, as it always has in this build. The help said `~/.hoocode/agent`.
- **Commands:** adds `plugin`, `migrate` and `app-server`. `hoocode resources` is gone from the help and now says to use `hoocode config`.
- **Flags that are not implemented are no longer listed:** `--export`, `--extension`/`-e`, `--no-extensions`, `--agent`, `--theme`, `--no-themes`, `--verbose`, `--platform`, `--enable-webtools`, `--enable-todowrite`, `--enable-semantic-index` and `--print-token-surface`. Each still fails with a clear "not yet supported" error if you pass it.
- **Examples and variables:** examples use Rust files; `HOOCODE_USER_AGENTS_DIR`, `HOOCODE_FULLSCREEN` and `HF_TOKEN` are listed; `HOOCODE_SHARE_VIEWER_URL` and the two `HOOCODE_WEBTOOLS_*` variables, which nothing reads, are gone.

### Changed: in-app text matches what ships (2026-10-22)
- **Slash commands:** `/share` is no longer offered (it only said "not available yet"). `/export` says it writes JSONL. `/reload` no longer mentions extensions.
- **Tips:** the `/plugin` and `hoo` alias tips are back in the rotation; the export tip no longer promises HTML or `/share`. A test checks that every tip names only commands that exist.
- **Built-in skills:** `canvas-design` is removed, and `artifact-design` no longer points at `/canvas` or `/new-canvas`. hoocode has no canvases.
- **`DocSearch`:** its description now says what it searches, the loaded skills, subagents and plugins, instead of promising documentation it does not index and a `ResolveMcpTools` tool that does not exist.

### Added: a demo in the README (2026-10-22)
- **`docs/assets/demo.gif`** shows the real binary fixing a bug in a small Rust crate: Read, then Edit and `cargo test` after approval, then the slash-command menu. Only the model is scripted (the mock LLM of the screen goldens); `scripts/demo/record.sh` records it again for each release.

### Added: docs and templates for contributors (2026-10-22)
- **New:** `CONTRIBUTING.md` (setup, the dev loop, tests and goldens, code style, releases), `SECURITY.md` (private reporting, what counts), `CODE_OF_CONDUCT.md`, issue templates (bug, feature, question) and a pull request template.
- **README rewritten for users:** what hoocode is, every install route that exists (install script, npm, pip, release archives, source), quick start, where configuration lives, and links to the docs.

## [0.1.41] - 2026-10-21

Versions 0.1.1 to 0.1.41 were released from `main` as PRs merged. The entries below were written as the changes landed, newest first, and are not split by version. Per-version notes are on the [GitHub releases](https://github.com/kolisachint/hoocode/releases) page.

### Fixed: subagents ran gated tools without asking (2026-10-21)
- **A subagent's Shell, Edit, Write, WebFetch and WebSearch calls now go through clearance.** They used to run unasked because the child (`--mode json`) has no screen. The child now asks its parent over its pipes: `{"type":"clearance_request","id","tool","input"}` on stdout, `{"type":"clearance_response","id","allow","reason"?}` on stdin.
- **In the TUI the parent's own gate decides,** so config rules and a session `always` apply once for the main agent and every subagent. The card names the subagent; the Agent block shows `◉ … holding for clearance` while it waits. Requests that arrive together queue instead of denying the card that is up. A child waiting on a person is not reaped as stalled.
- **Without a UI it fails closed.** A subagent of a `--print`, `--mode json` or rpc parent is denied what needs approval, and so is one whose parent quits, whose stdin closes, or whose task is cancelled. Allow a tool with `auto_allow` in `hoo-config.json`. The stderr note of `--print` and `--mode json` says so.

### Fixed: subagent reliability (2026-10-11)
- **Background tasks survive their run.** A task that settles after its run ended is delivered by the next run of the same session. Managers are kept per session (cap 64, idle first evicted).
- **A tool-only final message no longer blanks the summary.** The summary falls back to the last text. It says `(from an earlier turn)` only when tool calls came after that text; an empty aborted wrap-up does not count. New RPC command `get_last_assistant_text_with_origin`.
- **Shell calls time out after 600 s by default, inside subagents only.** The main session has no default limit. `timeout: 0` means no limit; `HOOCODE_BASH_DEFAULT_TIMEOUT_SECS` overrides the 600 s.
- **A tool in flight is bounded** by the larger of 15 min × load and its declared timeout. A tool with timeout 0 has no bound.
- **Nested subagents are not swept.** A child's own subagents run in their own process groups, so the post-reap sweep does not reach them.
- **A run cut short at its deadline settles `partial`** in the pool, matching `result.json`. It used to show `complete`.
- **`Read` on a directory returns a listing.**
- **`resume_task_id` takes the label** from a result's `resume_task_id:` line (e.g. `explore#1`). A raw task id still works.
- **Stalled children get SIGUSR1 first,** then a grace period, then SIGKILL. After a reaped child exits, its process group is swept.
- **Resumed sessions survive the dispatch prune** while their task is running or queued.

### Removed: hoocode-ts pin, shim and parity checks (2026-10-10)
- **hoocode fully replaces hoocode-ts.** The pinned TS checkout, the `hoocode-ts` shim (installer and release archives), the parity harness, the CI fixture fetch and the TS-comparison tests are gone.
- **Compaction tests use a generated session** in the old v1 format instead of the TS `large-session.jsonl`.
- **Moved:** `replay.json` to `crates/hoocode-code-main/tests/fixtures/`, and the dependency firewall check to `scripts/ci/`.

### Changed: model catalog comes from models.dev (2026-10-10)
- **New crate `hoocode-models-sync`** (`cargo run -p hoocode-models-sync --bin models-sync`) refreshes `data/models.json` from models.dev. Curated fields are kept and models are never removed automatically. Rules live in `data/overrides.json`.
- **A weekly workflow** (`models-sync.yml`) opens a PR when the data changes. It needs a `MODELS_SYNC_TOKEN` secret for that PR to run CI.
- **First sync:** 31 models added and 8 prices updated (DeepSeek, Fireworks, Anthropic cache read, Kimi K3 cache write).

### Changed: smaller target/ (2026-10-10)
- **Dev builds have `debug = false`.** A full build is 5.5 GB instead of 61 GB, and there are no `.o` debug files. Panic messages still show file:line.
- **`scripts/dev/prune_target.sh`** removes build output unused for 3 days, old names that started with the previous project name, and an incremental cache over 5 GB. It is a dry run by default; `--apply` deletes and `--if-over GB` skips small dirs. `CLAUDE.md` runs it at session start.

### Fixed: subagents are no longer stopped in the middle of a long tool (2026-10-10)
- **A running tool counts as progress.** The watchdog stopped any subagent that went 150s without a turn or tool event, so a long `cargo` build killed the agent mid-tool ("Ran out of time before completing."). Now it only stops a child that has no tool running. The heartbeat check and the 2-hour deadline are unchanged.
- **The footer no longer misses a branch switch made right after startup.** The git HEAD watcher took its baseline on a background task, so a HEAD change that landed first was never seen.

### Changed: footer has two modes (2026-10-10)
- **Alt+Z switches between full and compact.** `bare` is gone; a saved `bare` loads as compact, and `/chrome bare` gives an error.
- **The full footer has a fixed 22-cell left column**, so mode, context bar, model and tokens line up.
- **The compact footer is one row.**

### Changed: tool calls in peek and radar (2026-10-10)
- **Peek view:** every tool block has a 2-space left margin, and its output starts under the tool name. Read, Write and Edit sit on a light band (new optional theme token `toolBandBg`, which falls back to `toolPendingBg`).
- **Shell reads `● Shell  <cmd>`**, like the other tools, instead of `$ <cmd>`. No blank row after the call line.
- **Write shows a 5-line, line-numbered preview** of what it wrote.
- **Radar trims targets to 40 columns** with `…`, and shows only the first line of a command.

### Changed: less process between an idea and a release (2026-10-10)
- **Done = fmt, clippy and the tests of the crates you touched.** CI runs the whole workspace.
- **Screen goldens cut to 10 scenarios, run before a release.** Review bundles and the `tui-review` skill are removed.
- **CI:** a release no longer re-runs the gates (label `release:run-gates` forces them). macOS tests and subagent evals are off PRs. No test retries. Fuzzing uses a prebuilt `cargo-fuzz` and a cache.
- **The finished TS→Rust migration is archived** under `archive/`.

### Changed: subagents may run for 2 hours; AgentOutput can cancel (2026-10-10)
- **One 2-hour deadline for every subagent type.** The per-type 5-20 minute table is gone. Load scaling adds at most 30 minutes.
- **Poll and cancel with `AgentOutput`.** Poll by `task_id`; stop a run you no longer need with `AgentOutput(task_id, cancel: true)`.
- **Stall detection still reaps hung children early**, so a child stuck in a provider call does not hold the full deadline.

### Changed: header cursor blinks; wording cleanup (2026-10-10)
- **The header cursor blinks** every 530 ms, driven by the app clock (Ghostty ignores SGR 5). It stops
  after the first prompt, or while the view is scrolled back, and then stays solid.
- **Warnings use `⚠`** in the notification band, not `●`. One `WARNING_GLYPH` serves every warning line.
- **Ellipses are `…`** in the status and dialog labels: reloading, summarizing, auto-compacting,
  waiting for browser login.
- **Key names are lowercase** in hints: `esc`, `tab`, `ctrl+enter`.
- **Compaction cancelled** is a status line, not an error.
- **The header hint** no longer shows `ctrl+o more`. The header expands only under `verbose`.
- **The `ctrl+o` hint** on the tool-output row reads `to toggle radar and peek`.

### Added: scroll back while a picker is open, and a scrollbar (2026-10-10)
- **Scroll with a picker open.** PgUp/PgDn, Ctrl+Home/End and the wheel move the transcript while a
  picker or question has focus. Arrows, Enter, Esc and typing still go to the picker and never un-pin.
- **Scrollbar** in the last column while scrolled back: `┃` is the thumb, `░` the track. Click above
  the thumb to page up, below it to page down.

### Changed: footer is always two rows, layout B; the folder name is never dropped (2026-10-09)

### Changed: the tool output dial is radar/peek only (2026-10-09)
- **Two stops, not three.** The dial is `radar` and `peek`. The `full` stop is gone; a saved `full`
  view reads as `peek`.
- **Ctrl+O toggles** between `radar` and `peek`. Alt+O still cycles the dial.
- **The `ctrl+o to expand` hints are gone.** Truncated tool output now ends with `... (N more lines)`
  and no longer names a key.

### Added: app-server clients choose the effort and see the scope (2026-10-09)
- `thread/start`, `thread/resume` and `turn/start` take an optional `effort`. An explicit effort the model
  does not support is rejected, not silently changed.
- Switching to a scoped model applies its effort. Scoped models are listed first in `model/list`, with
  their `category` and `alias`, and each model reports the efforts it supports.
- Thread results include `reasoningEffort`. Names outside the model scope are rejected.

### Fixed: expired OAuth login says how to sign in again (2026-10-09)
- When an OAuth login has expired, the error now names the provider and the `/login` command to run,
  instead of the raw "No API key found" message. API-key providers are unchanged.

### Added: Claude Haiku 5.5 (2026-10-09)
- Added Claude Haiku 5.5 (`claude-haiku-5-5`) to the Anthropic model catalog: 1M context, 128K max output,
  reasoning, text and image input, $0.10 / $0.50 per MTok (cache read $0.01, cache write $0.125; the
  over-100K-token tier of $0.50 / $2.50 is not modelled). Hoocode-ts v0.6.0 does not ship it yet, so
  `scripts/models_overrides.json` adds it on each regeneration until the pin catches up.
- Haiku 5.5 uses adaptive thinking (no `budget_tokens`) and never sends `temperature`, which the API rejects.
  Haiku 4.5 is unchanged.

### Added: scoped models carry an effort and a category (2026-10-09)
- **`scopedModels` setting** in `settings.json`: an ordered list of `{ model, effort?, category?, alias? }`.
  It replaces `enabledModels` and `modelCategories`. A project `scopedModels` replaces the global list.
- **Migration:** on the first load, when `scopedModels` is missing, it is built once from `enabledModels`
  (a `:level` suffix becomes `effort`) and `modelCategories` (model to category), and written to disk.
  The old keys stay in the file and are no longer read. hoocode-ts does not see the new scope.
- **`/scoped-models` picker** has an effort column (`tab` cycles the supported levels) and a category
  column (`alt+j` cycles none, cheap, fast, standard, capable). Save writes the full entries, not ids only.
  `/settings` has a Models row that opens it.
- **Agent tool** takes `model` (a category or a scoped model) and `effort`. Tool results start with
  `[model: ...]`, naming the model that ran. `--models` still works for one run and is not saved.

### Removed: the Agent tool `complexity` parameter (2026-10-09)
- `complexity` is removed, not aliased. `model` is the only model parameter. The dispatch log line
  still prints a heuristic complexity estimate.

### Changed: tool names renamed; the old names are no longer accepted (2026-10-08)
- **New tool names:** `read` → `Read`, `bash` → `Shell`, `edit` → `Edit`, `write` → `Write`,
  `SearchCodebase` → `CodeSearch`, `SearchHooCode` → `DocSearch`, `ask_options` →
  `AskUserQuestion`, `webfetch` → `WebFetch`, `websearch` → `WebSearch`, `AgentOut` →
  `AgentOutput`. `Agent` and `TodoWrite` are unchanged.
- **No aliases for the old names.** They are unknown tools now. The legacy `Task` and
  `TaskOutput` aliases are deleted. Settings, permission rules, `enabled_tools`/`denied_tools`
  and agent `tools:` lists must use the new names.
- The model sees the built-in tools in this order: `Read`, `Shell`, `Edit`, `Write`,
  `CodeSearch`, `AskUserQuestion`, `DocSearch`, and the rest.

### Changed: the subagent tools are `Agent` and `AgentOut` (2026-10-06)
> Superseded 2026-10-08: `AgentOut` is now `AgentOutput`, and the `Task` and `TaskOutput`
> aliases described below were deleted.

- **`Task` → `Agent`, `TaskOutput` → `AgentOut`.** `Task` read as a to-do item while the tool starts
  a subagent run. The old names stay registered for one release as deprecated aliases that run the
  same executor, and the prompt's tool list marks them `deprecated alias for Agent; prefer Agent`.
- The transcript line names the tool: `Agent explore` (`Agent resume plan · background`) and
  `AgentOut explore#1 (wait)`. Tool results, notifications and error hints say `Agent`/`AgentOut`.
- Every place that checked for the subagent tool by name accepts both spellings: the agent list in
  the prompt, the footer indicator, the startup listing, the nested-agent `--tools` grant (pool and
  warm pool) and the tool-chain summary.

### Added: subagent evals and a dispatch ledger (2026-10-05)
- **Subagent reliability is now measured, not remembered.** `<cwd>/.hoocode/dispatch/ledger.jsonl`
  is an append-only line per dispatch **attempt** - agent, requested and resolved model, mode, depth,
  status, verifier verdict, confidence, wall clock, generated tokens, peak context, exit code and cause.
  Every terminal path in the pool writes one, including the ones that used to vanish: the inherited-model
  retry, a kill at the deadline, a cancelled task, a spawn failure. The file is bounded (rewritten past
  20k lines, newest 10k kept) and strictly best-effort - an unwritable ledger logs and drops, and never
  fails a dispatch. `result.json` still decides correctness; the ledger only records what happened.
- **`/subagent-stats [24h|7d|all]`** renders it in the TUI: attempts, usable rate, statuses,
  median/p90/max wall clock, tokens, fallback count, per-agent breakdown and the last five failures
  with their causes.
- **`scripts/eval/subagent_evals.py`** drives the real binary end to end - real parent session, real
  `Agent` tool (then `Task`), real pool, real child process - against a routable scripted mock provider
  (`scripts/eval/mock_provider.py`). Twelve scenarios cover the happy paths, the turn limit, an invalid
  tool call, a stream that dies mid-answer, the deadline wrap-up, the stall reaper, a region rejection
  that must fall back, a bad complexity tier and eight concurrent dispatches against five slots.
  Exits non-zero when a scenario deviates from its declared expectation; `--min-success` gates a build,
  `--repeat` measures flakiness, `--include-slow` adds the two minute-long probes. Reports land in
  `target/subagent-evals/`.
- **Fixed: concurrent ledger appends interleaved.** The record and its newline were two `write_all`
  calls, so eight simultaneous settles produced seven lines and one unparseable one. One write per
  record now, with a 400-line concurrency test. Found by the eval suite on the code the suite needed.
- **Fixed: a background dispatch was recorded as `blocking`.** The Task tool's background flag never
  reached the pool task, so `mode` in the ledger was wrong for every background run.


### Fixed: subagents stopped failing on almost every dispatch (2026-10-03)
- Subagents ran to completion in none of ten recorded dispatches. Seven fixes, detailed in
  `docs/design/subagents.md`.
- **Every subagent was killed after 5 minutes.** The per-agent timeout table was keyed on
  `edit`, `test` and `review` — agents this project does not ship — so no entry ever matched
  and every agent fell through to the 5-minute default. `code-review` died at exactly 300s
  three times holding up to 297s of finished work. Real per-agent deadlines now exist
  (`code-review`/`security-review` 15 min, `general-purpose` 20, `explore`/`plan` 10), and
  the warm worker pool's flat 3-minute limit follows the same table.
- **A subagent killed at its deadline lost everything it had finished.** `result.json` is
  written only after the run returns cleanly, so the kill discarded it. A child is now told
  its deadline up front and asked to wrap up shortly before it, so a run cut short reports
  its findings as a usable partial result instead of vanishing.
- **A subagent that died because its model was unreachable never retried on a reachable one.**
  Timed-out and stalled runs skipped the inherited-model fallback entirely, and the error
  classifier did not recognise region rejections (`requires Global regions`) or
  `finish_reason: error`. Both fixed; a cancelled run is still never retried.
- **The inherited-model fallback could silently do nothing.** When a caller passed a
  `complexity` tier, the fallback re-resolved that same tier and retried the identical model.
- **Reported token usage was wildly wrong.** The subagent budget summed each turn's whole
  context size, so a 15-turn run reported 1.6M tokens against a 35k budget. It now counts what
  the subagent generated; context size is reported separately as `peak_context`.
- A failed dispatch wrote a 256 KB `output.json` that duplicated the transcript already in
  `session.jsonl`. It now holds the outcome, the cause, and a short tail of stderr.

### Release: npm publish is now verified after it runs (2026-10-02)
- The npm publish loop moved from an inline shell loop in `binaries.yml` to
  `scripts/npm/publish_packages.py`, which publishes, then checks every package
  against the registry packument and fails the job if any is missing. A fresh
  publish is readable only after registry propagation — after v0.1.5, `darwin-x64`
  took ~11 minutes to appear — so a partial publish used to look exactly like a
  successful one. Re-runs still skip published versions, so a failed release is
  recovered by re-running `binaries.yml` for the same tag.
- `--verify-only` checks a published release without publishing, and reads the
  packument with cache busting (npm's CDN otherwise serves stale versions).

### Fixed: compaction and branch summaries on OpenCode Go (2026-10-02)
- Compaction (`/compact`, automatic context compaction, branch summaries) builds its own
  summarization request, which did not carry the session id, so OpenCode Go rejected it with
  `400 Request is missing x-opencode-session and cannot be routed efficiently`. Normal turns
  were unaffected — they already sent the header. Summarization now passes the session id
  through on every request (chat completions, responses, Anthropic Messages), and it is still
  omitted when there is no session. Two tests cover both directions.

### Pin bumped to hoocode v0.6.0 (2026-10-01)
- Model catalog regenerated from hoocode v0.6.0 (1228 models). It adds
  `anthropic/claude-sonnet-5-5`, `opencode-go/longcat-2.5-preview-free`, `opencode/gpt-6.1-sol`
  and others, and drops models upstream removed (e.g. `opencode-go/kimi-k2.6`).
- OpenCode Go: every request sends `user-agent: hoocode` and, when a session exists,
  `x-opencode-session` (Chat Completions, Responses and Anthropic Messages), even with prompt
  caching off. Go rejected requests without it: `400 Request is missing x-opencode-session`.
- Default models for `opencode-go`, `fireworks` and `together` are now Kimi K3. A test now
  fails when any provider default drops out of the catalog.
- Bundled theme JSONs match the pin (a test checks them against the pinned checkout).
- `migration/pin_drift.py` reports when upstream has released past the pin and prints the
  port checklist for a bump. `setup_hoocode.sh` installs with the pin's declared bun version.

### Migration paused, `hoocode` ready for use (2026-10-01)
- Every remaining ledger task is deferred by user decision: MCP (9.1, 10.11),
  webfetch/websearch (10.2e), the TS test ledger close-out (13.4) and phase 12. See the
  README's "Migration status" and §0.3 of the migration plan for what works and what doesn't.
- Interactive agent modes: `/mode`, `/plan`, `/grill`, `/approve` now act in the TUI. They
  notify, reload with the new mode's prompt and tool filter, and update the footer badge. alt+a
  cycles ask → plan → build → debug, and mode commands appear in autocomplete with
  argument completions (10.5e).
- Earlier in this cycle: phase 11 (the interactive TUI) is complete. That covers the chat
  view, selectors, input features, task panel, key bindings, thinking toggle and the
  external editor.

### Migration re-baseline (2026-09-24)
- Pinned the port to hoocode v0.5.89 (`a6cd96e7`). An audit found the earlier
  "100% complete" status overstated, and progress is now tracked in
  `migration/ledger.json` (see `docs/design/ts-to-rust-migration.md` §0).
- Added two-level done gates: Level 1 = cargo checks, Level 2 = rendered-TUI parity
  against hoocode via `migration/tui-parity/`.
- Removed the stale status reports (`MIGRATION_*.md`, `TEST_RECORD.md`,
  `E2E_TESTING_SUMMARY.md`, `OPENCODE_E2E_TEST_REPORT.md`, `QUICKSTART.md`).
- Live OpenCode checks moved to `scripts/live/` and
  `crates/hoocode-ai-provider-openai/tests/opencode_live.rs` (`#[ignore]`d). The API
  key now comes only from `OPENCODE_API_KEY`. A key previously committed in these
  files must be rotated.

### Added
- OpenCode API provider support (opencode, opencode-go)
- mimo-v2.5-free as default model for OpenCode provider
- Comprehensive E2E testing framework
- Vertex AI Application Default Credentials (ADC) support
- Service account JWT authentication for Google Cloud
- GCE/GKE metadata server authentication
- Windows virtual terminal input tweaks
- Paste-marker compression in editor
- Vim-style character jump (f/F) in editor
- Interactive OAuth login (Anthropic, GitHub Copilot)
- Permission gates for tool call approval
- Auto-migration from legacy ~/.hoocode settings
- Explicit --config CLI override
- Reasoning-item ID pairing in Azure provider

### Changed
- Improved provider configuration and model selection
- Enhanced error handling and user feedback
- Optimized streaming performance
- Updated documentation and test coverage

### Fixed
- Cargo fmt formatting issues
- Clippy warnings resolved
- Windows console input handling
- Context preservation in multi-turn conversations

## [0.1.0] - 2026-07-23

### Added
- Initial release of HooCode
- Rust migration from HooCode TypeScript framework
- 43 crates in workspace structure
- 640 tests passing
- Support for 6 LLM providers:
  - Anthropic (Claude)
  - OpenAI (GPT)
  - OpenCode (MiMo, DeepSeek, etc.)
  - Google (Gemini)
  - Azure OpenAI
  - Faux (testing)
- CLI with print and interactive modes
- JSON-RPC server mode
- Subagent pool and Task tool
- Core tools (read, write, edit, bash, grep, find, ls)
- MCP (Model Context Protocol) support
- WASM plugin extensions
- Session persistence and management
- Context compaction
- Cross-platform binary builds (Linux, macOS, Windows)
- GitHub Actions CI/CD pipeline
- crates.io publishing workflow

### Technical Details
- **Build System:** Cargo workspace with lockstep versioning
- **Minimum Rust Version:** 1.78
- **Test Coverage:** 640 tests across 43 crates
- **Clippy Warnings:** 0
- **CI Status:** All checks passing

### Supported Platforms
- Linux (x86_64)
- macOS (Intel, Apple Silicon)
- Windows (x86_64)

### Providers
| Provider | Models | Status |
|----------|--------|--------|
| Anthropic | Claude 3.5, Claude 4 | ✅ |
| OpenAI | GPT-4, GPT-4o | ✅ |
| OpenCode | MiMo, DeepSeek, Claude | ✅ |
| Google | Gemini 2.5 | ✅ |
| Azure | GPT-4, GPT-4o | ✅ |
| Faux | Test models | ✅ |
