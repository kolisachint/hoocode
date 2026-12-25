//! The `Video` tool: text-to-video and image-to-video.
//!
//! A video is a job at the provider that costs money, so it is not a stream like an image:
//! the job record reaches disk before the create call, the create call is sent once, and the
//! job id is saved before the first poll. A run that stops later can be fetched with
//! `action: "resume"`, which never creates.
//!
//! A call goes: [`schema::prepare_arguments`], [`preflight`](preflight::preflight) (every
//! check, the free estimate, canonical arguments), the permission gate, the placeholder (the
//! id), then the background [`run`].

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use hoocode_agent_types::AgentToolCall;
use hoocode_ai_types::{
    AbortSignal, Model, SignedUrl, VideoCost, VideoError, VideoJob, VideoPoll, VideoRequest,
};
use hoocode_code_task_store::TaskStore;
use hoocode_code_tool_api::{ToolContext, ToolDefinition, ToolOrigin};

mod preflight;
mod record;
mod run;
mod schema;

/// The model-facing name.
pub const VIDEO_TOOL: &str = "Video";

/// The most videos made at once in a session. A further call is refused, not queued.
pub const MAX_RUNNING: usize = 1;

/// A backend answer on its way.
pub type Pending<T> = Pin<Box<dyn Future<Output = Result<T, VideoError>> + Send>>;

/// The provider, with the session's credentials (`hoocode_ai_registry::videos`, or a fake in
/// tests). No call retries.
pub trait VideoBackend: Send + Sync {
    /// What the request would cost. Free to ask. `request` has no source picture.
    fn estimate(
        &self,
        model: Model,
        request: VideoRequest,
        image_to_video: bool,
    ) -> Pending<Option<VideoCost>>;
    /// Makes the job. `abort` stops it only before it is sent.
    fn create(&self, model: Model, request: VideoRequest, abort: AbortSignal) -> Pending<VideoJob>;
    fn poll(&self, model: Model, job_id: String) -> Pending<VideoPoll>;
    fn download(&self, url: SignedUrl) -> Pending<Vec<u8>>;
}

/// The model the user picked for videos, read fresh on every call. `Err` says what the user
/// must do; it is the text the model sees.
pub type ResolveVideoModel = Arc<dyn Fn() -> Result<Model, String> + Send + Sync>;

/// The signed-in model `provider/id` of a job made earlier, whatever is tagged now.
pub type FindVideoModel = Arc<dyn Fn(&str, &str) -> Result<Model, String> + Send + Sync>;

/// How long the run waits.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The first wait between polls; each one is longer, up to `max_poll`.
    pub first_poll: Duration,
    pub max_poll: Duration,
    /// The longest one run waits for a job.
    pub wait: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            first_poll: Duration::from_secs(3),
            max_poll: Duration::from_secs(10),
            wait: Duration::from_secs(600),
        }
    }
}

/// What the tool needs from the session.
#[derive(Clone)]
pub struct VideoToolOptions {
    pub resolve_model: ResolveVideoModel,
    pub find_model: FindVideoModel,
    pub backend: Arc<dyn VideoBackend>,
    /// Where running videos show as rows (`None` in tests that do not look at them).
    pub rows: Option<&'static TaskStore>,
    pub timing: Timing,
}

/// How many videos of this session are reserved or running.
pub fn running_videos(session_file: Option<&Path>) -> usize {
    run::running_in(&record::videos_dir(session_file))
}

/// What to tell the user when a session opens with a charged video that nobody is waiting
/// for: each one with a job id, and how to get it. `None` when there is none. It reads the
/// records only.
pub fn interrupted_notice(session_file: Option<&Path>) -> Option<String> {
    let dir = record::videos_dir(session_file);
    let ids: Vec<String> = record::resumable(&dir)
        .into_iter()
        .filter(|id| record::id_number(id).is_some_and(|n| !run::is_running(&dir, n)))
        .collect();
    (!ids.is_empty()).then(|| {
        format!(
            "Unfinished video: {}. It is already paid for; ask for it to be resumed.",
            ids.join(", ")
        )
    })
}

/// The `Video` tool definition.
pub fn create_video_tool_definition(options: VideoToolOptions) -> ToolDefinition {
    if let Some(store) = options.rows {
        store.set_row_actions(run::ROW_PREFIX, Some(Arc::new(run::VideoRows)));
    }
    let preflight_options = options.clone();
    let placeholder_options = options.clone();
    let execute_options = options;
    let prepare: hoocode_agent_types::PrepareArgumentsFn = Arc::new(schema::prepare_arguments);
    ToolDefinition {
        origin: ToolOrigin::BuiltIn,
        render: None,
        name: VIDEO_TOOL.into(),
        label: "Video".into(),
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
                run::placeholder(call, ctx, &placeholder_options)
            },
        )),
        ordered_start: false,
        abort_grace: None,
        preflight: Some(Arc::new(move |args, ctx: Option<&ToolContext>| {
            preflight::preflight(args, ctx, &preflight_options)
        })),
        execute: Arc::new(
            move |call_id: String, args, signal, _on_update, ctx: Option<&ToolContext>| {
                run::execute(call_id, args, signal, ctx.cloned(), execute_options.clone())
            },
        ),
    }
}
