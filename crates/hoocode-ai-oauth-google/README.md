# hoocode-ai-oauth-google

The two Google Cloud Code Assist logins: `google-gemini-cli` (Gemini CLI) and
`google-antigravity` (Antigravity).

Both are authorization-code + PKCE flows with a local callback server (ports 8085 and 51121)
racing a pasted redirect URL, followed by Cloud project discovery or provisioning
(`loadCodeAssist` / `onboardUser`).

Each flow ships the public installed-app client its upstream CLI uses (the same
IDs embedded by `google-gemini/gemini-cli` and Antigravity-compatible tooling;
Google's installed-app docs explicitly allow embedding these). Setting
`HOOCODE_GEMINI_CLI_CLIENT_ID` / `HOOCODE_GEMINI_CLI_CLIENT_SECRET` or
`HOOCODE_ANTIGRAVITY_CLIENT_ID` / `HOOCODE_ANTIGRAVITY_CLIENT_SECRET` overrides
the bundled value (the `HOOCODE_*` names are honored too).

The credentials carry `projectId` (and `email`) as extra fields; `get_api_key` returns the
JSON `{"token", "projectId"}` the `google-gemini-cli` provider expects.
