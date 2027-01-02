# Configuration

Everything hoocode keeps lives in **`~/.hoocode`**. Set `HOOCODE_CODING_AGENT_DIR`
to move it.

## Files

| File or folder | What it holds |
|---|---|
| `~/.hoocode/settings.json` | Global settings (`/settings` edits it) |
| `~/.hoocode/auth.json` | Logins and keys saved by `/login`. See [sign-in](login.md) |
| `~/.hoocode/models.json` | Your own providers and models, for example a local OpenAI-compatible server |
| `~/.hoocode/hoo-config.json` | Agent modes and tool approval rules, written on first run ([below](#modes-and-approvals)) |
| `~/.hoocode/skills/` | Skills |
| `~/.hoocode/themes/` | Custom themes, one JSON file each. `/theme` lists `auto`, the built-in themes `dark`, `dusk`, `high-contrast` (white text on black, for low vision), `light` and `paper`, and your files here (by file name, with the path shown). A theme may set `"inherits": "<name>"` to take the colors it leaves out from a built-in theme or another file here. Plugin and MCP tool names take the `toolExternal` color; a theme that leaves it out shows them in the tool name color. The `theme` setting also accepts `auto` (follows the terminal background). A file that does not load, or a name that is not a theme, shows a warning under theme diagnostics: a switch keeps the theme on screen, and at startup the built-in `dark` stands in until the setting is fixed. |
| `~/.hoocode/themes/defaults/` | Reference copies of the built-in themes (`dark.json`, `dusk.json`, `high-contrast.json`, `light.json`, `paper.json`) and `theme-schema.json`. hoocode writes them again after each upgrade, so they match the version you run; a copy you edit is replaced at the next upgrade. The folder is not a theme list: `/theme` never shows it. To start a custom theme, copy one up a level to `~/.hoocode/themes/`, rename it, and change what you need. A shorter theme can instead set `"inherits": "dark"` (or `"light"`, or another file in `~/.hoocode/themes/`) and keep only its own colors. For editor completion, set a custom theme's `"$schema"` to the local `theme-schema.json` path. |
| `~/.hoocode/sessions/` | Saved sessions |

Session names: a session starts with a two-word slug. After its first run and after each compaction, the cheapest model you scoped for the session's provider proposes a name, and keeps the old one unless the goal changed. A name you set with `/name` is never replaced. Print and json runs name once, at the end. To turn this off, set `"autoNameSessions": false` in `settings.json`.


## Per project

| File or folder | What it holds |
|---|---|
| `.hoocode/settings.json` | Project settings, merged over the global ones |
| `.hoocode/skills/` | Project skills |
| `AGENTS.md` or `CLAUDE.md` | Project instructions, read from the working folder and its parents |

## Environment variables

Each one is also listed by `hoocode --help`. Provider API keys (such as
`ANTHROPIC_API_KEY`) are not listed here. The variables for Google sign-in are in
[sign-in](login.md).

| Variable | What it does |
|---|---|
| `HOOCODE_OFFLINE` | Disable startup network operations when set to `1`, `true` or `yes`. |
| `HOOCODE_FULLSCREEN` | Set to `0` to run the interactive screen inline instead of full-screen. |
| `HOOCODE_USER_AGENTS_DIR` | Folder for user plugins and `mcp.json` (default: `~/.agents`). |
| `HOOCODE_PACKAGE_DIR` | Folder of hoocode's bundled files such as `CHANGELOG.md` (for Nix/Guix store paths). |
| `HOOCODE_CODING_AGENT_SESSION_DIR` | Session storage directory (overridden by `--session-dir`). |
| `HOOCODE_CA_CERT` | Path to an extra PEM CA bundle to trust for hoocode's own TLS traffic, including plugin (WASM) network requests, which connect directly and do not use `HTTPS_PROXY` yet (additive; verification stays on). Precedence: `--ca-cert` > this > `NODE_EXTRA_CA_CERTS`. |
| `HOOCODE_USE_SYSTEM_CA` | Also trust the OS/system CA store when set to `1`, `true` or `yes` (same as `--use-system-ca`). Applies to plugin (WASM) network requests too. |
| `NODE_EXTRA_CA_CERTS` | Path to an extra PEM CA bundle (the lowest-precedence CA source). |
| `HOOCODE_TELEMETRY` | Set to `1`, `true` or `yes`, or `0`, `false` or `no`, to override the `enableInstallTelemetry` setting (OpenRouter app attribution headers). |

## MCP servers

Declared in `~/.agents/mcp.json` (yours) and `.agents/mcp.json` (the project's).
hoocode asks before it starts servers a project declares. `/mcp` shows each server's
state, and `/mcp login <server>` signs in to one that needs it.

```json
{ "mcpServers": {
    "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
    "docs": { "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer ${DOCS_TOKEN}" } } } }
```

- A server that does not start says why, with its own last words, when hoocode starts and in
  `/mcp`. Fix it, or edit the file, then `/reload`: the servers start again.
- In the chat a call shows the tool's own name and its server: `create_issue mcp:github`. The model
  calls it `mcp__github__create_issue`, and a rule names it `mcp:github/create_issue`.
- A long result is cut at your tool output limit (`/settings`, **Tool output**: 800 lines or 32 KB),
  and the whole text goes to a file the agent can search. Plugin and browser tools have the same limit.
- A server that adds tools while it runs has them in the next turn.
- **Agents use a server only when their file lists it**: `tools: Read, mcp:github`. The built-in
  agents list none, as each agent would start every server again.

## Plugins

Plugins add skills, MCP servers and tools. They live in `~/.agents/plugins/`
(yours) and `.agents/plugins/` (the project's). Manage them with `/plugin` in a
session: add a marketplace, then install from it. A plugin's tools and MCP servers
are live as soon as you install, update or remove it, with no `/reload`. Its skills
load on `/reload`.

```text
/plugin marketplace add <git-url-or-owner/repo>
/plugin install <plugin>@<marketplace>
```

Two marketplaces are built in and trusted: `claude-plugins-official` and
`hoo-plugins` (`/plugin install webtools@hoo-plugins`). Installs from them need no
extra grant.

The same commands work from the shell, without a session: `hoocode install`,
`hoocode remove`, `hoocode list` and `hoocode plugin ...`. See
[Commands](commands.md).

A plugin may also ship a WASM component at `dev.hoocode/extension.wasm`. Its tools
appear to the model under the names the plugin gives them, with no prefix (`WebFetch`,
for example). They are live as soon as the plugin is installed, updated or removed, with
no `/reload`.

A plugin may also ship a native helper: a per-platform binary the plugin names in its `mcp.json` and describes in `extensions."dev.hoocode".native`. hoocode starts one helper per session on first use. Its tools appear under the names the plugin declares, with no prefix, and are live with no `/reload`. Only trusted plugins start helpers.

- The binary is downloaded once per version into `~/.hoocode/plugin-bin/<plugin>/<version>/`, checksum verified. To use an installed binary instead (offline or IT-approved installs), set an absolute path in your user `settings.json` (project settings are ignored: a cloned repo cannot redirect the helper):

```json
{ "nativeHelpers": { "<plugin>": { "binaryPath": "/abs/path" } } }
```

- Shell sees each started helper: `HOOCODE_HELPER_SOCKET_<PLUGIN>` is its socket, `HOOCODE_HELPER_BIN_<PLUGIN>` is the binary it was started from. A plugin's skill runs its CLI fallback through the binary variable, which is set from the first tool call on (subagents learn it on their first shared tool call). The binary is not on `PATH`.

- Each declared tool carries a permission hint. `read` runs without asking. `act` asks like an edit, and is denied where your mode denies Write or Edit. `dangerous` always asks unless your mode's `auto_allow` names it, even with `skip_permissions` (where nobody can answer, it stays blocked).
- Subagents get a helper's tools only when the plugin marks it shared. Other helpers are root-only, as are plain MCP plugin servers.
- Native helpers are not available in `hoocode app-server`: its sessions register no native tools. Single-session paths (TUI, print, json, rpc) are unaffected.

- Tool names. An MCP server's tool appears as `mcp__<server>__<tool>`, for example
  `mcp__github__create_issue`. `--tools`, `--disallowed-tools` and an agent's `tools`
  and `disallowedTools` take a name or a selector: `plugin:<plugin>` (every tool of a
  plugin), `plugin:<plugin>/<Tool>`, `plugin:*`, `mcp:<server>`, `mcp:<server>/<tool>`
  and `mcp:*`. An entry that is neither is malformed: `--tools` and `--disallowed-tools`
  stop with an error, an agent definition with one is rejected, and a permission rule with
  one stops hoocode from starting. The old `ext_*` and `mcp_*` names are gone, with no alias.
  The browser tools' names from before 1.0.33 (`browser_open`) still work.
  A bare name (`echo`, a plugin tool's name) is kept as written, and matches the tool of
  that name at start, case-insensitively. A name that matches no tool is ignored with a
  warning. Claude Code names with a hoocode alias (`Bash`, `Grep`) still map to the hoocode tool.
- Two plugin or MCP tools with the same name: the first one loaded is used, and the
  other is skipped with a diagnostic that names both. A plugin tool never replaces a
  built-in tool.

- A component runs only when its plugin is trusted, the same trust that lets the
  plugin's MCP servers start without a `/mcp` grant. An untrusted plugin's component
  is skipped, and the session says so under diagnostics.
- Web and browser tools are built in, so the `webtools` and `hoo-browser` plugins are no longer
  needed. An installed one keeps working while the built-in group is off. Turn the group on and
  the plugin is not used, and hoocode says so. See [Web](#web) and [Browser](browser.md).
- Network access for any plugin's tool, not only webtools, is the `WebFetch` permission
  category. A mode whose `enabled_tools` does not list `WebFetch` blocks that request
  ("not enabled") even when the plugin's own call runs, so list `WebFetch` in `enabled_tools`
  as well as `plugin:<plugin>`. Add `WebFetch` to `auto_allow` to answer the request without
  asking. `plugin:<plugin>` alone does not allow a plugin's network access.
- A plugin reads its own settings under `pluginConfig.<plugin>.<key>` in your user
  `settings.json` (`~/.hoocode/settings.json`). It is read from user settings only, never
  from a project's `.hoocode/settings.json`, so a cloned repository cannot point a plugin
  at its own server. Only string values are read. After you edit them, run `/reload`
  (or start a new session) for the plugin's tools to use the new values:

```json
{ "pluginConfig": { "webtools": { "braveApiKey": "..." } } }
```

- hoocode compiles each component once into `~/.hoocode/cache/wasm`. The folder is
  safe to delete; the next start compiles again.

`hoocode config` opens a list for turning skills, prompts and other resources on or
off. Themes are not in it: pick one with `/theme`.

## Herdr

Run hoocode in a [Herdr](https://herdr.dev) pane and it tells Herdr what it is
doing. Nothing to set up: it turns on by itself inside Herdr, and does nothing
anywhere else.

- The sidebar shows **working** during a turn, **idle** when hoocode waits for you,
  and **blocked** when it needs a decision (an approval card or a question).
- Herdr stores the command that reopens your session. After a Herdr restart, the
  pane opens the same session again (`hoocode --session <id>`).
- When you quit hoocode, it releases the pane.

To show the hoocode icon in Herdr desktop, save an icon (an SVG) as
`~/.config/herdr-app/my-icons/hoocode.svg` and add this to
`~/.config/herdr-app/programs.json`:

```json
{ "programs": {
    "hoocode": { "name": "hoocode", "icon": "my-icons/hoocode.svg",
                 "tint": false, "tile": "#09090B", "color": "#ffffff",
                 "match": ["hoo"], "run": ["hoocode"] } } }
```

## Screen

The screen has the transcript, one prompt row (` › `) and a status line under it that
holds the session, model, context use, cost and what hoocode is doing now. There
is no header, logo or frame; dialogs open as panes in the prompt's place.

- **Transcript**: one row per tool call, collapsed (`● Edit src/config.rs  +2 −2`).
  Click a header, or focus it and press `enter`, to show the full output; again to hide.
  A running Shell shows one dim tail line until it settles; a failed call stays collapsed.
- **Pinned transcript keys**: `ctrl+x u` focuses the newest block from the prompt, and `ctrl+x o` opens or closes all tool blocks.
  With a block focused and the prompt empty, `{` and `}` move between blocks,
  `enter` opens the focused block, `y` copies its raw output, and `esc` clears the
  focus. `End` goes back to live. Letters always type at the prompt. See
  [Keybindings](keybindings.md).
- **Themes**: `dark`, `dusk`, `high-contrast`, `light` and `paper`, and `auto` follows the terminal background and
  re-checks when it changes. Pick one with `/theme`, which also lists your own themes.
  A pick is saved to your global settings. If this repo's `.hoocode/settings.json` sets
  `theme`, that wins over the pick, and the picker says so.
  The older names (`daylight`, `deep-space`, `colorsafe-*`, `high-contrast-*` (the built-in is `high-contrast`), `warm-*`,
  `solarized-*`) are gone; a saved value that no longer exists shows a warning under
  theme diagnostics and the built-in `dark` stands in until you pick another theme.
- **No colour**: with `NO_COLOR` set, `TERM=dumb` or fewer than 256 colours, panes get
  light borders and the selected row keeps its ` › ` marker.
- **Removed**: the `/chrome` and `/color` commands and the `alt+z` key. Notices no longer
  pop up as a toast: a short one takes the status line's left side for a few seconds,
  a longer one sits as dim rows above the prompt.
- **First run**: with no working provider the Log in pane opens by itself. Esc closes it
  and the status line shows `not signed in  /login` until a provider works.

## Modes and approvals

`~/.hoocode/hoo-config.json` is written the first time hoocode runs:

```json
{
  "active_mode": "build",
  "safe_shell": true,
  "skip_permissions": false,
  "modes": {
    "ask": { "denied_tools": ["Write", "Edit"] },
    "debug": { "denied_tools": ["Write", "Edit"] },
    "plan": { "allowed_write_paths": [".hoocode/*"], "auto_allow": ["Write", "Edit"] },
    "build": {}
  }
}
```

- **`safe_shell`**: read-only commands (`ls`, `cat`, `head`, `grep`, `rg`, `wc`,
  `git status`, `git diff`, `git log`, and similar, joined by pipes or `&&`) run in every
  mode without asking. A redirect to a file, `$(…)`, `$VAR`, a flag that writes or runs
  a program (`sort -o`, `rg --pre`, `git diff --output`), `tail -f`, or any other
  program asks as usual. Set it to `false` to be asked for every command.
- **`skip_permissions`**: `true` runs every tool without asking, like
  `hoocode --skip-permissions` or `HOOCODE_SKIP_PERMISSIONS=1`. The mode rules still
  apply (ask mode still blocks Edit). Only the global file can turn it on; a project's
  `.hoocode/hoo-config.json` cannot.
- **Per mode**: `denied_tools` blocks tools, `enabled_tools` allows only the listed ones,
  `allowed_write_paths` limits Edit and Write to matching paths, `auto_allow` runs
  tools without asking, and `allowed_bash_commands` / `denied_bash_commands` take regexes.
  A key you leave out takes the shipped value above; set it (even to `[]`) to override.
- **Tool selectors in rules**: `denied_tools`, `enabled_tools` and `auto_allow` take the
  same selectors as `--tools`. A bare name (`WebFetch`) matches the tool of that name from
  any source, case-insensitively. `plugin:webtools` is every tool of that plugin,
  `plugin:webtools/WebFetch` one tool of it, `plugin:*` every plugin tool, `mcp:github`
  every tool of that MCP server and `mcp:github/create_issue` one of them. Plugin tools
  are not asked about one by one: their network access is asked as `WebFetch`, once per
  site. A malformed entry stops hoocode from starting, with a message that names the mode
  and the entry, until it is fixed.
- **Approval card** (`Allow Shell?`): press `1` to allow once, `2` to always allow
  (when offered), `3` to refuse and tell the agent why. `e` edits the command first, and
  any other letter starts typing a reply that `enter` sends as the reason. `enter`
  takes the highlighted option and `esc` refuses. An `access:` line appears only when
  the call writes, uses the network or pipes.
- **Always** on an approval card (`2`): for Shell it lasts for the session and covers
  that program; for other tools it adds the tool to the mode's `auto_allow` in this file.
- **Questions**: when the agent asks a question, `1`-`9` pick an answer, `tab` moves to
  the next question and `esc` skips it. The agent is told it was skipped and states the
  default it will use.
- A project can add rules in `.hoocode/hoo-config.json`: its `denied_tools` and
  `denied_bash_commands` add to yours. It cannot make anything run without asking:
  `auto_allow`, `safe_shell` and `skip_permissions` come from your file only, and so
  does `allowed_write_paths` when your file sets it.
- A write to hoocode's own project config (`.hoocode/*.json`, such as
  `.hoocode/hoo-config.json` or `.hoocode/settings.json`) always asks, in every mode and
  even with `skip_permissions`.

## Web

`WebFetch` reads a web page as plain text. `WebSearch` searches the web. Both are built in and
**off** until you turn them on: `/settings`, then **Tools**, then **[group] Web**. They join from
your next message. (The same switch is `"enableWeb": true` in `~/.hoocode/settings.json`.)

- **"Always" allows every site,** not only the one it was asked for.
- **Each new site asks first,** once per site in a call, also when a page redirects to another
  site. Add `WebFetch` to a mode's `auto_allow` to stop the question. A mode with an
  `enabled_tools` list must name `WebFetch`, and `WebSearch` to search.
- **Private addresses are refused** before you are asked: your own machine, your local network
  and cloud metadata addresses.
- **Search needs no key.** It uses DuckDuckGo. For Brave, Tavily or your own SearXNG, set this in
  your user settings:

```json
{ "web": { "searchProvider": "brave", "braveApiKey": "...", "searchFallback": "duckduckgo" } }
```

  The other keys are `tavilyApiKey`, `searxngUrl` and `searxngApiKey`. A setup you made for the
  webtools plugin (`pluginConfig.webtools`) is used when `web` does not set the same key.
- **Your settings only.** A project's `.hoocode/settings.json` cannot turn these tools on or
  change the search provider.
- **Certificates.** `--ca-cert` and `--use-system-ca` apply. The tools connect directly and do not
  use `HTTPS_PROXY` yet.
- `example.com` is read as `https://example.com`.
- A page that needs JavaScript has no text here. Use the [browser](browser.md) for it.
- Subagents have the tools too when their tool list names them, as `general-purpose` does.

## Videos

The `Video` tool makes a short video from a description, or animates a picture you name. It
uses Magic Hour and costs money. It is a core tool: the model has it as soon as you are logged in
to Magic Hour, and each video still asks first.

1. Get an API key from Magic Hour and set `MAGIC_HOUR_API_KEY`, or enter it with `/login`.
2. Ask for a video.

To turn it off, open `/settings`, then **Tools**, and switch **Video** off (`"enableVideo": false`
in `settings.json`). To pick another video model, open `/model` and press Enter on **Video**.

- **Cost.** Each video asks first and shows its length, resolution, model and Magic Hour's
  estimate of the credits (or says the cost is unknown). There is no "always". Adding `Video`
  to a mode's `auto_allow` in `hoo-config.json` stops the question, so videos are then made
  and charged without asking. Plan mode, and any mode that denies Write or Edit, blocks it.
- **Free plan.** Videos made on Magic Hour's Free plan are watermarked and are for
  non-commercial use only. The Free plan allows at most 10 seconds.
- **What is made.** 5 seconds by default, 10 at most, 480p, no sound. Text-to-video is 16:9.
  Animating a picture (PNG, JPEG or WebP) **uploads that file** to Magic Hour, and the video
  takes its shape.
- **There is no cancel.** Stopping in hoocode only stops the waiting: the job goes on at Magic
  Hour and stays charged. Ask to resume `vid-1` to fetch it, within the same session. If
  hoocode never got a job id, look in your Magic Hour library before asking for it again. Opening
  the session again names any unfinished video; nothing is fetched until you ask.
- **If a finished video cannot be downloaded** (refused, gone or over 64 MB), get it from your
  Magic Hour library.
- **Where files go.** The `videos` folder next to the session file, for example
  `sessions/<name>/videos/vid-1.mp4`, with a small record `vid-1.json`.
- One video at a time. In `--print` and `--mode json` nobody can answer the question, so a video is
  made there only when `auto_allow` names `Video`; the run then waits for it. A subagent asks you
  through the main session.

## Models

`/model` shows one model for each kind of work:

| Row | Used for |
|---|---|
| Main chat | What you type |
| Look-ups | Agents that read and search |
| Building | Agents that edit, test and run commands |
| Hard problems | Design, reviews, and work that failed twice |
| Pictures | The `Image` tool |
| Video | The `Video` tool |

Enter changes a row, `e` changes its effort, and `x` goes back to the main chat's model. Agents
use only the models you chose here. A row you left alone uses your main chat's model.

The choices are saved as `scopedModels` in `settings.json`, with `category` `fast` (look-ups),
`standard` (building) or `capable` (hard problems). An entry with an `alias` or a `*` that you
wrote by hand stays. `/scoped-models` is the old name of this pane.

## Images

The `Image` tool lets the model create a picture, or edit one you name, in the
background. It is a core tool: the model has it as soon as one of your logins can make images, and
each image still asks first. With no such login the tool is left out.

1. There is nothing to set up. hoocode uses the first verified model below that you have a login
   for, and the question names it. To turn the tool off, open `/settings`, then **Tools**, and
   switch **Image** off (`"enableImage": false` in `settings.json`).
2. To choose the model, open `/model`, move to **Pictures** and press Enter. The list holds
   the verified models below. Enter on one you have no login for opens its login, then uses it.
   `x` on the row lets hoocode pick again. The choice is kept in `scopedModels` as
   `"image": "only"`, or `"also"` when the model is a chat model too.
3. Ask for what you want in a normal chat, for example "make a picture of a fox in
   the snow" or "edit img-1 so the sky is dusk". The model calls `Image` with
   `action` (`create` or `edit`), `prompt`, and for an edit `source_image` (a file
   path, or an id like `img-1`). `aspect_ratio` (`1:1`, `3:2`, `2:3`, `16:9`,
   `9:16`) is optional. An edit without one keeps the shape of the source, or the closest of
   the five; the result says so when the shape changed.
   `size` (`1K`, `2K`, `4K`) is optional too: ask for a wallpaper, a print or "in 4K". Without
   it you get 1K. Only the Agnes model makes 2K and 4K; the others refuse them.

What to know before you use it:

- **Each image asks first, even with `skip_permissions`.** Choose allow once, or
  **always**. Always lasts for this session only, and is not written to
  `hoo-config.json`. Add `Image` to a mode's `auto_allow` to stop the question;
  that is your choice to make. Plan mode, and any mode that denies Write or Edit,
  blocks it. In the app-server, approval policy `never` blocks it unless `auto_allow`
  names it, and sandbox `read-only` blocks it.
- **It uses the provider's quota.** A failed image may still count. A failure says why
  (quota, login, policy, and so on) and is not retried, and hoocode does not try
  another model. After a quota or rate-limit failure, new images of that model and
  size are refused for 45 seconds without asking you. Another size may still work, and chat
  is not affected.
- **Editing uploads your image** to the provider of the chosen model. Create sends
  only the prompt.
- **A source image** can be up to 64 MB. It is scaled down before it is sent (2000 px on
  the longest side), so an edit of a 4K image starts from a smaller copy.
- **Where files go.** Each image is a new file, never a change to the source. It is
  saved in the `images` folder next to the session file, for example
  `sessions/<name>/images/img-1.png`. Without a session file (`--no-session`) it goes
  to a folder in the temp directory. The model gets the path, and looks at the file once
  with `Read` to check it. That sends the picture to the chat model and uses some tokens.
- **`/new` and forks.** `/new` lets a running image finish, and it is saved in the old
  session's `images` folder. A fork has its own `images` folder, so its ids start again
  at `img-1`. To edit an older image from a fork, give its full path, not its id.
- At most 2 images run at once; a third call is refused until one ends. Running images
  show in the task pane, with a stop key (`x`, twice).
- It works in every mode. In `--print` and `--mode json` nobody can answer the question, so an image
  is made there only when `auto_allow` names `Image`; the run then waits for it. A subagent asks you
  through the main session. Not with `--light`.

Verified models (`crates/hoocode-ai-models/data/image-models.json`). A model is listed
only after a live check passes:

| Provider / model | Create | Edit |
|---|---|---|
| `openai-codex/gpt-6-luna` | yes | yes |
| `openai-codex/gpt-5.6-luna` | yes | yes |
| `openai-codex/gpt-5.6-terra` | yes | no |
| `opencode-go/gpt-6-luna` | yes | no |
| `opencode-go/gpt-5.6-luna` | yes | no |
| `opencode-go/grok-4.7` | yes | yes |
| `cloudflare-workers-ai/@cf/black-forest-labs/flux-2-klein-4b` | yes | yes |
| `agnes/agnes-image-2.5-flash` | yes | yes |

`opencode-go/gpt-6-luna`, the Cloudflare model and the Agnes model take the aspect ratio as
a size. The other models get the shape in the prompt, and the image may come out in
another shape. The result says so.

The last two are **image-only models**: tag one with `i` as above; they are never chat
models. Both sign in with `/login`, **Use an API key** (see [sign-in](login.md#image-providers)).
The Cloudflare model takes a source image under 512×512, so hoocode scales a larger one
down before an edit.
