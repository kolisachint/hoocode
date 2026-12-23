//! The `Image` tool (see the crate README and `docs/design/agent.md`).

use std::sync::Arc;

use hoocode_ai_stream::AssistantMessageEventStream;
use hoocode_ai_types::{Context, Model, SimpleStreamOptions};
use hoocode_code_task_store::TaskStore;
use hoocode_code_tool_api::{ToolDefinition, ToolError};

/// The model-facing name.
pub const IMAGE_TOOL: &str = "Image";

/// The most images generated at once in a session. A further call is refused, not queued.
pub const MAX_RUNNING: usize = 2;

/// The model the user picked for images, read fresh on every call. `Err` says what the user
/// must do; it is the text the model sees.
pub type ResolveImageModel = Arc<dyn Fn() -> Result<Model, String> + Send + Sync>;

/// Sends one request with the session's credentials (`hoocode_ai_registry::stream_simple`
/// with auth applied, or a fake in tests).
pub type ImageStreamFn = Arc<
    dyn Fn(Model, Context, SimpleStreamOptions) -> Result<AssistantMessageEventStream, ToolError>
        + Send
        + Sync,
>;

/// What the tool needs from the session.
#[derive(Clone)]
pub struct ImageToolOptions {
    pub resolve_model: ResolveImageModel,
    pub stream: ImageStreamFn,
    /// Where running images show as rows (`None` in tests that do not look at them).
    pub rows: Option<&'static TaskStore>,
}

/// The `Image` tool definition.
pub fn create_image_tool_definition(_options: ImageToolOptions) -> ToolDefinition {
    todo!("wave 1")
}
