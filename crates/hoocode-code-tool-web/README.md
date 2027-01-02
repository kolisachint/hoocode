# hoocode-code-tool-web

The built-in `WebFetch` and `WebSearch` tools. They are off until `enableWeb` is on.

The page reading and the searching are the `webtools-*` crates (MIT, the code the webtools plugin
also runs). This crate adds the HTTP side and the tool definitions.

- Every request hop is checked before it connects: scheme and literal address, then the session's
  permission gate (once per origin in a call), then the resolved addresses (the SSRF block in
  `hoocode-ai-util`). The connection goes to the checked addresses only, and never through a proxy.
- Certificates come from `hoocode_ai_util::tls`, as for every other request of hoocode.
- `SearchConfig` picks the search provider: DuckDuckGo without a key, or Brave, Tavily or SearXNG.

`create_web_tool_definitions` is the one entry point; `hoocode-code-cli` calls it.
