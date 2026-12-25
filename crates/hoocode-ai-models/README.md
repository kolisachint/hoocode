# hoocode-ai-models

LLM model registry and discovery for hoocode AI

Part of the [hoocode](https://github.com/kolisachint/hoocode) Rust workspace.

Lookup logic over the model catalog (the `catalog` module, `data/`). Providers and each
provider's models keep the catalog's order.


The model catalog as data. `data/models.json` lists hoocode's LLM models, grouped
by provider, in hoocode's order. `data/image-models.json` lists the chat models verified to
generate images. Lookup logic lives in `src/lib.rs` and `src/image_models.rs`.

## Where the data comes from

`models.json` is generated from [models.dev](https://models.dev/api.json) by the
`models-sync` tool (crate `hoocode-models-sync`). It never removes an entry. It
refreshes what models.dev reports (prices, and new models), and it keeps the
fields models.dev cannot tell us: `api`, `baseUrl`, `headers`, `compat`,
`thinkingLevelMap` and `name`.

Image-only models (`Model::is_image_only`, REST endpoints) are not on models.dev under their
provider, so they are `add` entries in `overrides.json`. Its `image_models` key names the ones
the sync checks: models.dev's modalities for the entry (or for the `like` entry of another
provider) must be image-only output and the same input. A contradiction fails the sync; missing
data is only reported.

`image-models.json` is not generated, and it is not a copy of any provider's catalog. It is
the verified list: each row is a catalog model (`provider` and `id` in `models.json`) that a live check saw return
an image: a chat model (API `openai-responses` or `openai-codex-responses`) through the hosted
`image_generation` tool, or an image-only model through its REST endpoint. `maxSource` is the
longest side of a source image the model takes. `resolutions` lists the sizes it makes (`1K`,
`2K`, `4K`; only `1K` when absent). Before this change it listed OpenRouter image models; those
rows are gone.

A row changes only after a live check. Run `scripts/live/check_image_models.py` by hand (it
sends one small image per row, so it costs money; the default is a dry run). It records the
day in `verified` and the file type in `format` (`png` or `jpeg`). Add a row, change a
row, or drop one only with that check's output in hand. The tests in
`tests/it/image_models.rs` check the shape of the list (rows exist in `models.json`, the
format and the date are valid, no duplicates).

## Regenerate

Run from the workspace root:

    cargo run -p hoocode-models-sync --bin models-sync

Useful flags:

- `--dry-run` prints the report and writes nothing.
- `--input FILE` reads a saved `api.json` instead of fetching it. Handy for
  offline work and for reviewing a change before it lands.

The tool prints a report: what was added, which prices changed, which prices
differ upstream but were not applied, what was skipped and why. Read it before
you commit.

## Weekly bot PR

`.github/workflows/models-sync.yml` runs the tool every Monday at 06:00 UTC, and
on demand. If the output changed, it opens a PR on branch `bot/models-sync` with
the report as the PR body. Review the report, check the zero prices and the
price changes, then merge.

The PR needs the `GH_TOKEN` secret (a fine-grained PAT). A PR opened
with the default `GITHUB_TOKEN` does not trigger CI.

## Overrides

`data/overrides.json` holds the hand-maintained rules. The tool reads it on every
run. It has five keys:

- `add`: full model entries hoocode ships that models.dev does not list. An entry
  is added only when it is missing, so the file can rebuild the catalog from
  nothing.
- `allow`: a map from provider to the upstream model ids that may be added as new
  entries. A provider listed here adds only the ids on its list. Existing entries
  are not affected. It also gates mirrors (see below): only allowlisted ids are
  ever mirrored.
- `exclude`: `{ "provider": ..., "id": ... }` pairs that are never emitted, even
  when models.dev lists them. Use this to drop a model for good. This is also
  how dead models leave the catalog: the weekly report lists every entry
  models.dev no longer carries as "kept … not listed upstream any more" (and
  flags upstream-deprecated ones as "deprecated upstream, kept"), and a
  reviewer moves the confirmed-dead ones here. Nothing is removed automatically,
  so a pinned `scopedModels` id never vanishes without a human saying so.
- `image_models`: `{ "provider", "id", "like"? }` for image-only entries of `add` (see above).
- `keep_prices`: providers whose prices are never refreshed from models.dev. Their
  own API is the source of truth (for example `openrouter`). Differences are still
  reported as "prices differ upstream, not applied".

## What the sync never does

- It does not delete an entry. A model models.dev no longer lists is kept and
  counted in the report as "kept … not listed upstream any more", with an extra
  "deprecated upstream, kept" line when models.dev flags it as deprecated.
  Remove it with `exclude` if it should go — see above for the review loop.
- It does not overwrite a real price with a zero or missing one. models.dev often
  has `0` where it has no price.
- It does not change curated fields (`reasoning`, `input`, context and output
  limits). A disagreement is reported as drift and not applied.
- It does not set `thinkingLevelMap` on new entries. Review new reasoning models
  for it by hand.

## Mirrored providers

Some hoocode providers are not on models.dev at all (`google-antigravity`), so
the sync could never add their new models — every new release meant a hand-made
catalog edit. Instead, `MIRRORS` in the sync tool maps such a provider to the
provider it tracks (today: `google-antigravity` tracks `google`). Every id in
`overrides.json`'s `allow` list for the mirror that the source block carries is
copied into the mirror's block with the mirror's wire format (`api`, `baseUrl`,
`headers`, `compat`) and the source's curated fields (reasoning,
`thinkingLevelMap`, inputs, limits, cost), reported as "mirrored N: …".

Adding a future model to a mirrored provider is a one-line `allow` change:
allowlist the id, and the next weekly sync copies it in automatically. Removing
one works the same as everywhere else, via `exclude`.

Antigravity's `gemini-4-hydrogen-sonar` is an exception: its live ID is not in
the `google` source block on models.dev, so it is kept as a complete entry in
`overrides.json`'s `add` list. The old Antigravity Gemini 4 IDs are excluded.

Part of the [hoocode](https://github.com/kolisachint/hoocode) Rust workspace.
