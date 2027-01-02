# Browser

Web pages your agents can click, fill in, and read. It is built in, and **off** until you turn
it on: `/settings`, then **Tools**, then **[group] Browser**. The tools join from your next
message. (The same switch is `"enableBrowser": true` in `~/.hoocode/settings.json`; a project's
settings cannot set it.) macOS and Linux only.

You need Chrome or Chromium on the machine. The first use downloads
agent-browser, the program that drives it, at a
fixed version and with its checksum checked. hoocode does not contain either one.

To read a page that needs no clicks, [WebFetch](configuration.md#web) is faster and cheaper.

If you have the `hoo-browser` plugin: it keeps working while the built-in browser is off. Turn the
built-in one on and the plugin is not used; remove it with `/plugin`. Logins you made in its
browser stay, as both use the same data folder.

## What it does

One shared Chromium serves the whole session. Each agent gets its own tabs,
and each agent's first tab opens its own window. An agent never sees another
agent's tabs. Full isolation (popups, downloads) needs the hoo fork of
agent-browser (versions with a `-hoo.N` suffix, the version hoocode downloads); with
upstream agent-browser the helper runs in a safe mode (`BrowserTabs` lists
and closes only the lease's own tab) and popups/downloads isolation is not
guaranteed. Subagents get the tools too (`general-purpose` has them), so the main session and its
subagents browse side by side.

The loop is the same every time: `BrowserOpen` a URL, `BrowserSnapshot` for
the page's refs, `BrowserAct` on a ref, `BrowserScreenshot` to look. Act on
refs from the snapshot, never on coordinates from memory.

## Tools

| Tool | What it does | Asks |
|---|---|---|
| `BrowserOpen` | Open a URL in your tab | No (`read`) |
| `BrowserSnapshot` | Accessibility tree: refs for acting, text for reading | No (`read`) |
| `BrowserAct` | Click, fill, select, check, uncheck, hover, or press a ref | Yes (`act`) |
| `BrowserScreenshot` | Screenshot of your tab, returned as an image | No (`read`) |
| `BrowserTabs` | List or close your tabs; root can adopt a finished agent's tabs | Yes (`act`) |
| `BrowserWait` | Wait for time, text, a ref, or page load | No (`read`) |
| `BrowserNav` | Back, forward, reload | Yes (`act`) |
| `BrowserEval` | Run JavaScript in your tab | Always (`dangerous`) |

These tools were called `browser_open`, `browser_snapshot` and so on before 1.0.33. The old names
still work in permission rules, modes, agents and `--tools`.

`act` asks like an edit, and a mode that changes nothing (`ask`) refuses it. `dangerous` always asks, even with
`skip_permissions`. Prefer snapshot, act, and wait; use eval only to read
state the snapshot cannot show. Its approval card shows the whole script.

A long snapshot is cut at your [tool output limit](configuration.md#mcp-servers), and the whole
text goes to a file the agent can search.

If Chrome is missing or stops, the next call says why. Put it right and ask again: there is no
need to restart hoocode.

In an app built on `hoocode app-server`, each thread has its own browser. One browser at a time
has your saved logins; another that runs beside it starts without them.

Limits: 4 tabs per agent, 24 per helper. A tab idle for 10 minutes closes.

## Settings

Defaults fit most setups. These environment variables change them. (Their names from when the
browser was a plugin, `HOO_BROWSER_...`, work too.)

| Variable | What it does |
|---|---|
| `HOOCODE_BROWSER_BACKEND` | `chromium-headless` (default) or `chromium-headed`. `chrome` and `lightpanda` answer not yet supported |
| `HOOCODE_BROWSER_HEADED=1` | Same as the headed backend |
| `HOOCODE_BROWSER_CHROME` | Path to Chromium or Chrome. Else agent-browser's own install, else common install paths |
| `HOOCODE_BROWSER_AGENT_BROWSER` | Path to the agent-browser CLI. Else the copy in the data dir, else `PATH` |
| `HOOCODE_BROWSER_DATA` | Where the helper keeps its profile and logs. hoocode sets it to `~/.agents/plugin-data/hoo-browser`. The daemon sockets live under the per-session runtime dir, not here |

## Long tail

Cookies, network, recording, and the rest the eight tools do not cover: run
the helper's CLI through Shell. It calls the helper scoped to your own tabs.
The binary is not on `PATH`: use the variable, which is set from your first
browser tool call on (a subagent's Shell learns it on its first shared tool
call).

```bash
"$HOOCODE_HELPER_BIN_HOO_BROWSER" cli snapshot
```

## Data

Two homes. Under the data folder (`HOOCODE_BROWSER_DATA`): the Chromium
profile, the pinned `agent-browser` binary, and the logs (`hoo-browser.log`
with per-call timings, `chromium-stderr.log`). Under the per-session runtime
dir (the helper socket's parent, removed when the session ends): the
agent-browser daemon sockets (`ab/`) and the helper-owned
`agent-browser-config.json` (`{}`).
