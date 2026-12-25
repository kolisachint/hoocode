# hoocode-code-tool-image

The `Image` tool: creates a new image, or edits an existing one, in the background.

The image comes from the scoped model with `image` set (see `hoocode_ai_models::image_models`):
a chat model with a hosted `image_generation` tool, or an image-only model behind a REST endpoint
(`Model::is_image_only`, served by `hoocode-ai-provider-openai`'s `images`). The file is saved in the session's `images/`
folder and the model gets its path, never the pixels.

- `action` is `create` or `edit`; `aspect_ratio` is one of `1:1`, `3:2`, `2:3`, `16:9`, `9:16`.
  `size` is `1K` (the default), `2K` or `4K`; a model takes the ones in its catalog row
  (`resolutions`), and preflight refuses the rest by name. The schema lists all three as an enum. Accepted spellings (`Create`, `16x9`) are rewritten to the
  canonical value before validation; a value that cannot be accepted is refused by preflight with
  a friendly message, never by the validator.
- An edit with no `aspect_ratio` gets the ratio closest to its source, on a model that takes the
  ratio as a field (`sizes`). The canonical arguments then hold `aspect_ratio_from: "source"`,
  which the approval shows. A model that reads the shape in words is not told one. A result that
  lost the source's shape says so.
- Preflight reports every problem in one message. Unknown keys are refused with a fix.
- A saved image never overwrites a file. If the reserved name is taken by the time the image is
  back, it is saved under the next free id, and the result names that id and path.
- After a quota or rate-limit failure, preflight refuses that model and size until the limit's
  time is over or an image of them works. The session keeps the record (`ImageHealth`), apart from chat health.
- The result's `details` hold the seconds the provider took and the usage it reported, if any.
- At most two images run per session. A run that ends (result, error, panic) frees its slot.
- An error ends with `Not retried.`; a provider's 401, 403 or 429 is read as a whole number, not
  inside a longer request id. A policy refusal is checked before a login refusal.
