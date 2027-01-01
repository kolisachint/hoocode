# hoocode-code-browser

The built-in browser. hoocode starts itself a second time under the name `hoo-browser`
(a link to its own binary, see `hoocode-code-cli` `bundled.rs`); that process is the helper:
one Chromium per hoocode session, one tab lease per agent, MCP over a Unix socket.

- `tools.json`: the eight tools the model sees, with their permission hints.
- `server.rs`, `state.rs`: the MCP server, the agents and their leases.
- `exec.rs`: one agent-browser call per tool call.
- `backend.rs`: finds or downloads agent-browser (pinned, sha256 checked), starts Chromium.
- `client.rs`: `hoo-browser cli ...` from an agent's Shell.

agent-browser is Apache-2.0. It is run as an external program and never copied in here.

The code came from `kolisachint/hoo-browser-plugin` 0.1.11 (MIT, same author) on 2027-01-01.
Real-browser tests: `HOO_BROWSER_IT=1 cargo nextest run -p hoocode-code-browser`.
