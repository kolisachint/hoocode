# hoocode-code-tool-image

The `Image` tool: creates a new image, or edits an existing one, in the background.

The image comes from a chat model with a hosted `image_generation` tool (the scoped model with
`image` set, see `hoocode_ai_models::image_models`). The file is saved in the session's `images/`
folder and the model gets its path, never the pixels.
