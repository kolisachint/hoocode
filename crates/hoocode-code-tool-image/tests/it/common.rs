//! Shared fakes: a model picker, a scripted fake stream, a session folder, and the calls a
//! test makes (preflight, placeholder, execute), as the loop makes them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use hoocode_agent_types::{AgentToolCall, AgentToolResult};
use hoocode_ai_stream::create_assistant_message_event_stream;
use hoocode_ai_types::{
    AbortSignal, AssistantMessage, Content, Context, ImageContent, Model, OnPayload,
    SimpleStreamOptions, StopReason,
};
use hoocode_ai_util::SchemaOrigin;
use hoocode_code_media::clipboard_image::rgba_to_png;
use hoocode_code_tool_api::{ToolContext, ToolDefinition, ToolError, ToolOrigin};
use hoocode_code_tool_image::{ImageHealth, ImageLimit, ImageStreamFn, ImageToolOptions};
use serde_json::{json, Value};

/// A model as the catalog would list it.
pub fn model(provider: &str, id: &str) -> Model {
    Model {
        id: id.into(),
        name: id.into(),
        api: "fake-images".into(),
        provider: provider.into(),
        base_url: String::new(),
        reasoning: false,
        thinking_level_map: None,
        input: vec!["text".into()],
        cost: Default::default(),
        context_window: 0,
        max_tokens: 0,
        headers: None,
        compat: None,
    }
}

/// The model the user picked. The tool reads it on every call.
#[derive(Clone)]
pub struct Picker(pub Arc<Mutex<Result<Model, String>>>);

impl Picker {
    pub fn new(provider: &str, id: &str) -> Self {
        Picker(Arc::new(Mutex::new(Ok(model(provider, id)))))
    }

    pub fn set(&self, picked: Result<Model, String>) {
        *self.0.lock().unwrap() = picked;
    }
}

/// The Agnes model: image-only, takes the ratio and the size as fields.
pub fn agnes() -> Picker {
    let mut picked = model("agnes", "agnes-image-2.5-flash");
    picked.api = "agnes-images".into();
    let picker = Picker::new("agnes", "agnes-image-2.5-flash");
    picker.set(Ok(picked));
    picker
}

/// The request body after the tool's hook, from `body`.
pub fn shaped(call: &Call, body: Value) -> Value {
    hoocode_runtime::block_on_entry(OnPayload::apply(
        call.options.on_payload.as_ref(),
        body,
        &call.model,
    ))
}

/// What the fake provider answers with.
#[derive(Clone)]
pub enum Reply {
    /// An image (its bytes) as the first content block.
    Image(Vec<u8>),
    /// Text only, no image.
    Text(String),
    /// A finished answer with no content and this diagnostic (an image call that gave no image).
    Diagnostic(serde_json::Value),
    /// A stream that ends with `stop_reason: error` and this message.
    Error(String),
    /// A stream that ends `aborted`.
    Aborted,
    /// The stream call itself fails with this message.
    StreamError(String),
    /// The stream call panics.
    Panic,
    /// A stream that never ends; only an abort stops the run.
    Hang,
}

/// One call the tool made to the fake provider.
#[derive(Clone)]
pub struct Call {
    pub model: Model,
    pub context: Context,
    pub options: SimpleStreamOptions,
}

/// Every call the fake provider got.
#[derive(Clone, Default)]
pub struct Calls(pub Arc<Mutex<Vec<Call>>>);

impl Calls {
    pub fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    pub fn last(&self) -> Call {
        self.0.lock().unwrap().last().cloned().expect("one call")
    }
}

fn message(
    model: &Model,
    content: Vec<Content>,
    stop: StopReason,
    error: Option<String>,
) -> AssistantMessage {
    AssistantMessage {
        content,
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        stop_reason: stop,
        error_message: error,
        timestamp: hoocode_ai_types::now_ms(),
        ..Default::default()
    }
}

/// A stream function that answers with `reply` and records each call.
pub fn fake_stream(reply: Reply) -> (ImageStreamFn, Calls) {
    let calls = Calls::default();
    let log = calls.0.clone();
    let stream: ImageStreamFn = Arc::new(
        move |model: Model, context: Context, options: SimpleStreamOptions| {
            log.lock().unwrap().push(Call {
                model: model.clone(),
                context: context.clone(),
                options: options.clone(),
            });
            match &reply {
                Reply::Image(bytes) => {
                    let stream = create_assistant_message_event_stream();
                    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                    let content = vec![Content::Image(ImageContent {
                        data,
                        media_type: "image/png".into(),
                    })];
                    stream.end(Some(message(&model, content, StopReason::Stop, None)));
                    Ok(stream)
                }
                Reply::Text(text) => {
                    let stream = create_assistant_message_event_stream();
                    let content = vec![Content::text(text.clone())];
                    stream.end(Some(message(&model, content, StopReason::Stop, None)));
                    Ok(stream)
                }
                Reply::Diagnostic(diagnostic) => {
                    let stream = create_assistant_message_event_stream();
                    let mut answer = message(&model, vec![], StopReason::Stop, None);
                    answer.diagnostics = Some(vec![diagnostic.clone()]);
                    stream.end(Some(answer));
                    Ok(stream)
                }
                Reply::Error(text) => {
                    let stream = create_assistant_message_event_stream();
                    stream.end(Some(message(
                        &model,
                        vec![],
                        StopReason::Error,
                        Some(text.clone()),
                    )));
                    Ok(stream)
                }
                Reply::Aborted => {
                    let stream = create_assistant_message_event_stream();
                    stream.end(Some(message(&model, vec![], StopReason::Aborted, None)));
                    Ok(stream)
                }
                Reply::StreamError(text) => Err(text.clone().into()),
                Reply::Panic => panic!("the provider exploded"),
                Reply::Hang => Ok(create_assistant_message_event_stream()),
            }
        },
    );
    (stream, calls)
}

/// A record of image limits that each last `ttl`.
pub struct FakeHealth {
    ttl: Duration,
    limits: Mutex<HashMap<String, (Instant, String)>>,
}

impl FakeHealth {
    pub fn new(ttl: Duration) -> Arc<Self> {
        Arc::new(Self {
            ttl,
            limits: Mutex::default(),
        })
    }
}

impl ImageHealth for FakeHealth {
    fn limit(&self, provider: &str) -> Option<ImageLimit> {
        let limits = self.limits.lock().unwrap();
        let (at, message) = limits.get(provider)?;
        let retry_in = self
            .ttl
            .checked_sub(at.elapsed())
            .filter(|left| !left.is_zero())?;
        Some(ImageLimit {
            message: message.clone(),
            retry_in,
        })
    }

    fn limited(&self, provider: &str, message: &str) {
        self.limits
            .lock()
            .unwrap()
            .insert(provider.into(), (Instant::now(), message.into()));
    }

    fn worked(&self, provider: &str) {
        self.limits.lock().unwrap().remove(provider);
    }
}

/// The tool's options: the picker, the stream, a health record of its own, and optional rows.
pub fn options(
    picker: &Picker,
    stream: ImageStreamFn,
    rows: Option<&'static hoocode_code_task_store::TaskStore>,
) -> ImageToolOptions {
    let picker = picker.clone();
    ImageToolOptions {
        resolve_model: Arc::new(move || picker.0.lock().unwrap().clone()),
        stream,
        health: FakeHealth::new(Duration::from_secs(45)),
        rows,
    }
}

/// A session: a temp folder, with `session.jsonl` as the session file.
pub struct Session {
    pub root: tempfile::TempDir,
    pub ctx: ToolContext,
}

pub fn session() -> Session {
    let root = tempfile::tempdir().expect("temp dir");
    let ctx = ToolContext {
        session_file: Some(root.path().join("session.jsonl")),
        cwd: Some(root.path().to_path_buf()),
        ..Default::default()
    };
    Session { root, ctx }
}

/// The session's images folder (`session/images`).
pub fn images_dir(session: &Session) -> PathBuf {
    session.root.path().join("session").join("images")
}

/// Writes a real PNG of `width` x `height` as `name` in the images folder.
pub fn write_png(dir: &Path, name: &str, width: u32, height: u32) -> PathBuf {
    std::fs::create_dir_all(dir).expect("images dir");
    let rgba = vec![200u8; (width * height * 4) as usize];
    let bytes = rgba_to_png(width, height, rgba).expect("png");
    let path = dir.join(name);
    std::fs::write(&path, &bytes).expect("write png");
    path
}

/// A PNG of `width` x `height` as bytes (what the fake provider returns).
pub fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    rgba_to_png(width, height, vec![90u8; (width * height * 4) as usize]).expect("png")
}

/// A JPEG header with the frame size (no pixels): enough for the sniff and the size.
pub fn jpeg_bytes(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&[0x03, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9]);
    bytes
}

/// The call as the loop sees it: the raw arguments, the preflight, and the placeholder.
pub struct Background {
    pub canonical: Value,
    pub placeholder: String,
}

/// Preflight, then placeholder, for one call with id `id`.
pub fn start(
    def: &ToolDefinition,
    ctx: &ToolContext,
    id: &str,
    args: Value,
) -> Result<Background, String> {
    let canonical = preflight(def, ctx, args)?;
    let call = AgentToolCall {
        id: id.into(),
        name: "Image".into(),
        arguments: canonical.clone(),
        origin: ToolOrigin::BuiltIn,
    };
    let placeholder = (def.background_placeholder.as_ref().expect("placeholder"))(&call, Some(ctx))
        .expect("the placeholder text");
    Ok(Background {
        canonical,
        placeholder,
    })
}

/// Preflight, as the loop runs it: `prepare_arguments`, then the real schema validator (the
/// TypeBox origin, as the built-in tools use), then the preflight hook. A schema refusal is a
/// test failure: the friendly text must come from preflight, never from the validator.
pub fn preflight(def: &ToolDefinition, ctx: &ToolContext, args: Value) -> Result<Value, String> {
    let prepared = (def.prepare_arguments.as_ref().expect("prepare"))(args);
    let validated = hoocode_ai_util::validate_tool_arguments(
        &def.name,
        &def.parameters,
        &prepared,
        SchemaOrigin::TypeBox,
    )
    .unwrap_or_else(|message| panic!("the schema refused the call before preflight: {message}"));
    (def.preflight.as_ref().expect("preflight"))(validated, Some(ctx))
}

/// Runs the background execute with the canonical arguments.
pub fn run(
    def: &ToolDefinition,
    ctx: &ToolContext,
    id: &str,
    canonical: &Value,
    signal: Option<AbortSignal>,
) -> Result<AgentToolResult, ToolError> {
    (def.execute)(id.into(), canonical.clone(), signal, None, Some(ctx))
}

/// The text of a result: its one text block.
pub fn text_of(result: &AgentToolResult) -> String {
    match result.content.as_slice() {
        [Content::Text(text)] => text.text.clone(),
        other => panic!("expected one text block, got {other:?}"),
    }
}

/// The error text of a failed run.
pub fn error_text(result: Result<AgentToolResult, ToolError>) -> String {
    match result {
        Ok(result) => panic!("expected a failure, got {}", text_of(&result)),
        Err(error) => error.to_string(),
    }
}

/// The `create` arguments of a prompt.
pub fn create(prompt: &str) -> Value {
    json!({"action": "create", "prompt": prompt})
}

/// [`definition`] with a health record the test shares between definitions.
pub fn definition_with(picker: &Picker, reply: Reply, health: Arc<FakeHealth>) -> ToolDefinition {
    let mut options = options(picker, fake_stream(reply).0, None);
    options.health = health;
    hoocode_code_tool_image::create_image_tool_definition(options)
}

/// Builds the definition with the given picker and reply.
pub fn definition(picker: &Picker, reply: Reply) -> (ToolDefinition, Calls) {
    let (stream, calls) = fake_stream(reply);
    let def = hoocode_code_tool_image::create_image_tool_definition(options(picker, stream, None));
    (def, calls)
}
