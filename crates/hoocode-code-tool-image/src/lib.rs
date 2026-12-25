//! The `Image` and `Video` tools (see the crate README and `docs/design/agent.md`). The
//! `Video` tool is in [`video`]; it shares the files and error classes here.
//!
//! A call goes: schema validation (`prepare_arguments` first, so friendly errors win), then
//! [`preflight`](preflight::preflight) (every check, canonical arguments), then the permission
//! gate, then the placeholder (the id and the file path), then the background run.

use std::sync::Arc;
use std::time::Duration;

use hoocode_agent_types::AgentToolCall;
use hoocode_ai_stream::AssistantMessageEventStream;
use hoocode_ai_types::{Context, Model, SimpleStreamOptions};
use hoocode_code_task_store::TaskStore;
use hoocode_code_tool_api::{ToolContext, ToolDefinition, ToolError, ToolOrigin};

mod errors;
mod files;
mod header;
mod manager;
mod preflight;
mod request;
mod schema;
pub mod video;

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

/// An image limit (quota or rate) that is still in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageLimit {
    /// The provider's own message.
    pub message: String,
    /// When an image may be tried again.
    pub retry_in: Duration,
}

/// The record of image limits, by key: a model and a size (see `preflight::limit_key`). The session owns it, so it outlives one tool
/// definition and the time a limit holds is set in one place.
pub trait ImageHealth: Send + Sync {
    /// The limit in force for `key`, if any.
    fn limit(&self, key: &str) -> Option<ImageLimit>;
    /// An image of `key` failed on a quota or rate limit.
    fn limited(&self, key: &str, message: &str);
    /// `key` made an image.
    fn worked(&self, key: &str);
}

/// What the tool needs from the session.
#[derive(Clone)]
pub struct ImageToolOptions {
    pub resolve_model: ResolveImageModel,
    pub stream: ImageStreamFn,
    pub health: Arc<dyn ImageHealth>,
    /// Where running images show as rows (`None` in tests that do not look at them).
    pub rows: Option<&'static TaskStore>,
}

/// How many images of this session are reserved or running (the cap counts these).
pub fn running_images(session_file: Option<&std::path::Path>) -> usize {
    manager::running_in(&files::images_dir(session_file))
}

/// The `Image` tool definition.
pub fn create_image_tool_definition(options: ImageToolOptions) -> ToolDefinition {
    if let Some(store) = options.rows {
        store.set_row_actions(manager::ROW_PREFIX, Some(Arc::new(manager::ImageRows)));
    }
    let preflight_options = options.clone();
    let placeholder_options = options.clone();
    let execute_options = options;
    let prepare: hoocode_agent_types::PrepareArgumentsFn = Arc::new(schema::prepare_arguments);
    ToolDefinition {
        origin: ToolOrigin::BuiltIn,
        render: None,
        name: IMAGE_TOOL.into(),
        label: "Image".into(),
        description: schema::DESCRIPTION.into(),
        prompt_snippet: Some(schema::PROMPT_SNIPPET.into()),
        prompt_guidelines: Vec::new(),
        parameters: schema::parameters_schema(),
        prepare_arguments: Some(prepare),
        execution_mode: None,
        background: true,
        background_when: None,
        background_placeholder: Some(Arc::new(
            move |call: &AgentToolCall, ctx: Option<&ToolContext>| {
                manager::placeholder(call, ctx, &placeholder_options)
            },
        )),
        ordered_start: false,
        abort_grace: None,
        preflight: Some(Arc::new(move |args, ctx: Option<&ToolContext>| {
            preflight::preflight(args, ctx, &preflight_options)
        })),
        execute: Arc::new(
            move |call_id: String, args, signal, _on_update, ctx: Option<&ToolContext>| {
                manager::execute(call_id, args, signal, ctx.cloned(), execute_options.clone())
            },
        ),
    }
}
