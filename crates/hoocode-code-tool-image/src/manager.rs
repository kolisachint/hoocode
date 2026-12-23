//! The images in progress: their ids, the cap, their task-store rows, and the background run.
//!
//! Every image is a slot, keyed by its tool call id. A slot is reserved at the placeholder (the
//! loop makes placeholders in call order), so two calls in one batch get different ids. A slot
//! stays after its run, so an id is never handed out twice in this process. Only `running`
//! slots count against the cap. The slots are process-wide: a session is its images folder.

use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use hoocode_agent_types::{AgentToolCall, AgentToolResult};
use hoocode_ai_models::{image_model, image_models, ImageModel};
use hoocode_ai_stream::AssistantMessageEventStream;
use hoocode_ai_types::{AbortSignal, AssistantMessage, Content, Model, StopReason};
use hoocode_code_media::clipboard_image::extension_for_image_mime_type;
use hoocode_code_media::{detect_supported_image_mime_type, resize_image, ImageResizeOptions};
use hoocode_code_task_store::{
    ActionNotifier, CreateTaskOptions, RowAction, RowActions, TaskPatch, TaskSource, TaskStatus,
    TaskStore,
};
use hoocode_code_tool_api::{ToolContext, ToolError};
use hoocode_runtime::io_handle;
use serde_json::json;
use tokio::runtime::{Handle, RuntimeFlavor};

use crate::errors::{failed_text, from_provider, no_image, Failure, Reason};
use crate::files::{ensure_dir, format_id, ids_on_disk, images_dir, save_image_free};
use crate::header;
use crate::preflight::Canonical;
use crate::request::{
    build_context, new_session_id, request_options, unique_token, BodyShape, RUN_TIMEOUT,
};
use crate::schema::{Action, AspectRatio};
use crate::ImageToolOptions;

/// The task-store key prefix of the image rows (`image:<session hash>:img-<n>`).
pub const ROW_PREFIX: &str = "image:";

/// The most characters of a prompt shown as a row title.
const TITLE_MAX: usize = 60;

/// Accepted deviation of the picture's shape from the asked ratio, as a fraction.
const SHAPE_TOLERANCE: f64 = 0.10;

/// One image: its id, its row, its call and its abort.
struct Slot {
    dir: PathBuf,
    id: u32,
    call_id: String,
    key: String,
    running: bool,
    abort: AbortSignal,
}

static SLOTS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());

fn slots() -> MutexGuard<'static, Vec<Slot>> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The reservation a call holds.
struct Claim {
    id: u32,
    key: String,
    abort: AbortSignal,
    dir: PathBuf,
}

/// The images of `dir` that are reserved or running.
pub fn running_in(dir: &Path) -> usize {
    slots()
        .iter()
        .filter(|slot| slot.running && slot.dir.as_path() == dir)
        .count()
}

/// The row key of image `id` in `dir`.
fn row_key(dir: &Path, id: u32) -> String {
    let mut hasher = DefaultHasher::new();
    dir.hash(&mut hasher);
    format!("{ROW_PREFIX}{:x}:{}", hasher.finish(), format_id(id))
}

/// The verified model of a `provider/id` key.
pub fn verified_by_key(key: &str) -> Option<&'static ImageModel> {
    image_models()
        .iter()
        .find(|model| format!("{}/{}", model.provider, model.id) == key)
}

/// The file extension of a verified model's `format`.
fn format_ext(format: &str) -> &'static str {
    let mime = if format == "jpeg" {
        "image/jpeg"
    } else {
        "image/png"
    };
    extension_for_image_mime_type(mime).unwrap_or("png")
}

/// Takes the next free id of `dir`: above every file on disk and every slot of the folder.
fn reserve(
    call_id: &str,
    dir: &Path,
    prompt: &str,
    model: &str,
    rows: Option<&'static TaskStore>,
) -> Claim {
    let claim = {
        let mut all = slots();
        let on_disk = ids_on_disk(dir).into_iter().max().unwrap_or(0);
        let in_slots = all
            .iter()
            .filter(|slot| slot.dir.as_path() == dir)
            .map(|slot| slot.id)
            .max()
            .unwrap_or(0);
        let id = on_disk.max(in_slots) + 1;
        let key = row_key(dir, id);
        let abort = AbortSignal::new();
        all.push(Slot {
            dir: dir.to_path_buf(),
            id,
            call_id: call_id.to_owned(),
            key: key.clone(),
            running: true,
            abort: abort.clone(),
        });
        Claim {
            id,
            key,
            abort,
            dir: dir.to_path_buf(),
        }
    };
    if let Some(store) = rows {
        publish_start(store, &claim.key, prompt, model);
    }
    claim
}

/// The call's own reservation when it has one (the placeholder made it), else a new one.
fn claim_or_reserve(
    call_id: &str,
    dir: &Path,
    prompt: &str,
    model: &str,
    rows: Option<&'static TaskStore>,
) -> Claim {
    {
        let all = slots();
        if let Some(slot) = all
            .iter()
            .find(|slot| slot.running && slot.call_id == call_id)
        {
            return Claim {
                id: slot.id,
                key: slot.key.clone(),
                abort: slot.abort.clone(),
                dir: slot.dir.clone(),
            };
        }
    }
    reserve(call_id, dir, prompt, model, rows)
}

/// Frees the call's slot. The slot keeps its id, so it is never reused.
fn release(call_id: &str) {
    for slot in slots().iter_mut() {
        if slot.running && slot.call_id == call_id {
            slot.running = false;
        }
    }
}

/// The prompt as a row title: its first line, at most [`TITLE_MAX`] characters.
fn short_title(prompt: &str) -> String {
    let first = prompt.trim().lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return "(image)".into();
    }
    if first.chars().count() > TITLE_MAX {
        let head: String = first.chars().take(TITLE_MAX - 1).collect();
        format!("{head}\u{2026}")
    } else {
        first.to_owned()
    }
}

fn publish_start(store: &TaskStore, key: &str, prompt: &str, model: &str) {
    store.upsert_keyed(
        key,
        &short_title(prompt),
        CreateTaskOptions {
            source: Some(TaskSource::Image),
            key: Some(key.to_owned()),
            subagent_mode: Some(model.to_owned()),
            ..Default::default()
        },
        TaskPatch {
            status: Some(TaskStatus::InProgress),
            note: Some(None),
            action: Some(Some(RowAction::Abort)),
            ..Default::default()
        },
    );
}

fn publish_end(store: &TaskStore, key: &str, status: TaskStatus, note: Option<String>) {
    if let Some(task) = store.find_keyed(key) {
        store.update(
            task.id,
            TaskPatch {
                status: Some(status),
                note: Some(note),
                action: Some(None),
                ..Default::default()
            },
        );
    }
}

/// The panel's Abort on an image row: aborts the run, unless it has ended.
pub struct ImageRows;

impl RowActions for ImageRows {
    fn perform(&self, key: &str, action: RowAction, _notify: ActionNotifier) -> Result<(), String> {
        if action != RowAction::Abort {
            return Err("Only an image row can be stopped.".into());
        }
        let all = slots();
        match all.iter().find(|slot| slot.key == key) {
            Some(slot) if slot.running => {
                slot.abort.abort();
                Ok(())
            }
            Some(_) => Err("That image is already done.".into()),
            None => Err("That image is gone.".into()),
        }
    }
}

/// The placeholder of a background call: reserves the id and the row, and says where the file
/// will be. `None` (the loop's generic line) when the call's arguments are not canonical.
pub fn placeholder(
    call: &AgentToolCall,
    ctx: Option<&ToolContext>,
    options: &ImageToolOptions,
) -> Option<String> {
    let canonical = Canonical::from_args(&call.arguments).ok()?;
    let entry = verified_by_key(&canonical.model)?;
    let dir = images_dir(ctx.and_then(|c| c.session_file.as_deref()));
    let claim = claim_or_reserve(
        &call.id,
        &dir,
        &canonical.prompt,
        &canonical.model,
        options.rows,
    );
    let path = claim.dir.join(format!(
        "{}.{}",
        format_id(claim.id),
        format_ext(&entry.format)
    ));
    Some(format!(
        "{} started. It will be saved to {}. You will get a message when it is done; keep working or end your turn.",
        format_id(claim.id),
        path.display()
    ))
}

/// Frees the call's slot when the run ends, on every path: a result, an error, or a panic
/// (the drop runs while the panic unwinds).
struct Release(String);

impl Drop for Release {
    fn drop(&mut self) {
        release(&self.0);
    }
}

/// Settles the call's row, when it has one.
fn settle(rows: Option<&'static TaskStore>, key: &str, status: TaskStatus, note: Option<String>) {
    if let Some(store) = rows {
        publish_end(store, key, status, note);
    }
}

/// The `execute` of a background call. It blocks until the image is saved or has failed.
pub fn execute(
    call_id: String,
    args: serde_json::Value,
    signal: Option<AbortSignal>,
    ctx: Option<ToolContext>,
    options: ImageToolOptions,
) -> Result<AgentToolResult, ToolError> {
    let canonical = match Canonical::from_args(&args) {
        Ok(canonical) => canonical,
        Err(message) => return Err(format!("Image failed: {message}. Not retried.").into()),
    };
    let dir = images_dir(ctx.as_ref().and_then(|c| c.session_file.as_deref()));
    let claim = claim_or_reserve(
        &call_id,
        &dir,
        &canonical.prompt,
        &canonical.model,
        options.rows,
    );
    let (id, key, rows) = (format_id(claim.id), claim.key.clone(), options.rows);
    let outcome = run_blocking(async move {
        let _release = Release(call_id);
        generate(&canonical, &claim, signal, &options).await
    });
    match outcome {
        Some(Ok(result)) => {
            settle(rows, &key, TaskStatus::Done, None);
            Ok(result)
        }
        Some(Err(failure)) => {
            settle(
                rows,
                &key,
                failure.reason.status(),
                Some(failure.reason.note().into()),
            );
            Err(failed_text(&id, &failure.body).into())
        }
        None => {
            settle(
                rows,
                &key,
                TaskStatus::Failed,
                Some("stopped unexpectedly".into()),
            );
            Err(failed_text(&id, "the run stopped unexpectedly.").into())
        }
    }
}

/// Runs `future` on the `hoocode-io` runtime and waits for it. The caller is a tool's sync
/// execute, which runs on a runtime worker, so the wait is `block_in_place` on a multi-thread
/// runtime. `None` when the future panicked.
fn run_blocking<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> Option<T> {
    let (tx, rx) = mpsc::sync_channel::<T>(1);
    drop(io_handle().spawn(async move {
        let _ = tx.send(future.await);
    }));
    let received = match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| rx.recv())
        }
        _ => rx.recv(),
    };
    received.ok()
}

/// One image run, from the model check to the saved file.
async fn generate(
    canonical: &Canonical,
    claim: &Claim,
    signal: Option<AbortSignal>,
    options: &ImageToolOptions,
) -> Result<AgentToolResult, Failure> {
    // The model the user picked at approval must still be the one picked now.
    let model =
        (options.resolve_model)().map_err(|message| Failure::plain(Reason::Error, message))?;
    let key = format!("{}/{}", model.provider, model.id);
    if key != canonical.model {
        return Err(Failure::plain(
            Reason::Error,
            format!(
                "the image model changed after approval (was {}, now {key}). Ask the user to approve the call again.",
                canonical.model
            ),
        ));
    }
    let entry = image_model(&model.provider, &model.id).ok_or_else(|| {
        Failure::plain(
            Reason::Error,
            format!("{key} is not verified for images. Ask the user to tag another image model in /scoped-models."),
        )
    })?;
    if canonical.action == Action::Edit && !entry.edit {
        return Err(Failure::plain(
            Reason::Error,
            format!("{key} is not verified for editing. Ask the user to tag another image model in /scoped-models."),
        ));
    }

    let source = match &canonical.source {
        Some(path) => Some(load_source(path)?),
        None => None,
    };
    let ratio = canonical.ratio;
    let context = build_context(
        &canonical.prompt,
        ratio,
        source
            .as_ref()
            .map(|(mime, data)| (mime.as_str(), data.as_str())),
    );

    // The provider sees the child signal: the panel's Abort, the run's signal and the timeout
    // all fire it.
    let child = claim.abort.clone();
    let request = request_options(
        new_session_id(),
        child.clone(),
        BodyShape::new(entry, ratio),
    );
    let forward = signal.map(|parent| {
        let child = child.clone();
        tokio::spawn(async move {
            parent.cancelled().await;
            child.abort();
        })
    });
    let answer = match (options.stream)(model.clone(), context, request) {
        Err(error) => Err(from_provider(&model.provider, &error.to_string())),
        Ok(stream) => await_answer(stream, child, RUN_TIMEOUT).await,
    };
    if let Some(task) = forward {
        task.abort();
    }
    let message = answer?;
    save_answer(&message, &model, canonical, claim)
}

/// Waits for the answer of one stream. It ends on the run timeout (which aborts `child`, so
/// the provider stops too) or on the abort of `child` (the panel's Abort, the run's signal).
async fn await_answer(
    stream: AssistantMessageEventStream,
    child: AbortSignal,
    timeout: Duration,
) -> Result<AssistantMessage, Failure> {
    tokio::select! {
        result = tokio::time::timeout(timeout, stream.result()) => match result {
            Ok(message) => Ok(message),
            Err(_) => {
                child.abort();
                Err(Failure::plain(
                    Reason::Timeout,
                    "the image did not finish in 4 minutes. The provider may still have counted it.",
                ))
            }
        },
        _ = child.cancelled() => Err(Failure::plain(
            Reason::Cancelled,
            "cancelled. The provider may still have counted it.",
        )),
    }
}

/// Reads the source for the model: the bytes as base64, resized to the defaults when needed.
fn load_source(path: &Path) -> Result<(String, String), Failure> {
    let bytes = std::fs::read(path).map_err(|e| {
        Failure::plain(
            Reason::Error,
            format!("the source image could not be read: {e}."),
        )
    })?;
    let mime = detect_supported_image_mime_type(&bytes).ok_or_else(|| {
        Failure::plain(
            Reason::Error,
            "the source image is not a PNG, JPEG, GIF or WebP image.",
        )
    })?;
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let resized =
        resize_image(&data, Some(mime), ImageResizeOptions::default()).ok_or_else(|| {
            Failure::plain(
                Reason::Error,
                "the source image could not be prepared for the model.",
            )
        })?;
    Ok((resized.mime_type, resized.data))
}

/// Takes the first image of the answer, saves it, and makes the result.
fn save_answer(
    message: &AssistantMessage,
    model: &Model,
    canonical: &Canonical,
    claim: &Claim,
) -> Result<AgentToolResult, Failure> {
    match message.stop_reason {
        StopReason::Aborted => {
            return Err(Failure::plain(
                Reason::Cancelled,
                "cancelled. The provider may still have counted it.",
            ))
        }
        StopReason::Error => {
            let text = message.error_message.as_deref().unwrap_or("unknown error");
            return Err(from_provider(&model.provider, text));
        }
        _ => {}
    }
    let image = message.content.iter().find_map(|block| match block {
        Content::Image(image) => Some(image),
        _ => None,
    });
    let Some(image) = image else {
        let said: String = message
            .content
            .iter()
            .filter_map(|block| match block {
                Content::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        return Err(no_image(&said));
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(image.data.as_bytes())
        .map_err(|_| {
            Failure::plain(
                Reason::Error,
                "the provider returned an image that is not valid base64.",
            )
        })?;
    let mime = detect_supported_image_mime_type(&bytes).ok_or_else(|| {
        Failure::plain(
            Reason::Error,
            "the provider returned data that is not a PNG, JPEG, GIF or WebP image.",
        )
    })?;
    let (width, height) = header::dimensions(&bytes).ok_or_else(|| {
        Failure::plain(Reason::Error, "the provider's image has no readable size.")
    })?;
    // The real type decides the extension, not the one the model was reserved with.
    let ext = extension_for_image_mime_type(mime).unwrap_or("png");
    ensure_dir(&claim.dir).map_err(|e| {
        Failure::plain(
            Reason::Error,
            format!("{e}. The provider may still have counted it."),
        )
    })?;
    // The name reserved at the placeholder may be taken by now: the image still gets saved,
    // under the next free id, and the result names that id.
    let (saved, path) =
        save_image_free(&claim.dir, claim.id, ext, &bytes, &unique_token()).map_err(|e| {
            Failure::plain(
                Reason::Error,
                format!("the image was made but could not be saved: {e}. The provider may still have counted it."),
            )
        })?;

    let label = format_id(saved);
    let mut text = format!(
        "{label} done. Saved to {} ({width}\u{d7}{height}, {}). Use Read to look at it.",
        path.display(),
        canonical.model
    );
    if saved != claim.id {
        text.push_str(&format!(
            " {} was taken, so the image is {label}.",
            format_id(claim.id)
        ));
    }
    if let Some(ratio) = canonical.ratio {
        if shape_is_off(width, height, ratio) {
            text.push_str(&format!(
                " Asked for {}; the model chose another shape.",
                ratio.label()
            ));
        }
    }
    let details = json!({
        "imageId": label,
        "path": path.to_string_lossy(),
        "width": width,
        "height": height,
        "model": canonical.model,
        "action": canonical.action.as_str(),
    });
    Ok(AgentToolResult {
        content: vec![Content::text(text)],
        details,
        terminate: false,
    })
}

/// Whether the picture's shape is more than [`SHAPE_TOLERANCE`] away from the asked ratio.
fn shape_is_off(width: u32, height: u32, ratio: AspectRatio) -> bool {
    let (asked_w, asked_h) = ratio.dims();
    let asked = asked_w / asked_h;
    let actual = f64::from(width) / f64::from(height);
    ((actual - asked) / asked).abs() > SHAPE_TOLERANCE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_titles_keep_the_first_line_and_cut_at_sixty() {
        assert_eq!(short_title("  a fox\nin snow  "), "a fox");
        assert_eq!(short_title(""), "(image)");
        let long = "x".repeat(100);
        let title = short_title(&long);
        assert_eq!(title.chars().count(), TITLE_MAX);
        assert!(title.ends_with('\u{2026}'));
    }

    #[test]
    fn a_tall_picture_is_not_off_for_nine_by_sixteen() {
        assert!(!shape_is_off(1024, 1820, AspectRatio::Tall916));
        assert!(shape_is_off(1024, 1024, AspectRatio::Tall916));
        assert!(!shape_is_off(1024, 1024, AspectRatio::Square));
    }

    #[test]
    fn a_stream_that_never_ends_times_out_and_stops_the_provider() {
        let stream = hoocode_ai_stream::create_assistant_message_event_stream();
        let child = AbortSignal::new();
        let failure = hoocode_runtime::block_on_entry(await_answer(
            stream,
            child.clone(),
            Duration::from_millis(20),
        ))
        .expect_err("no answer in time");
        assert_eq!(failure.reason, Reason::Timeout);
        assert!(child.aborted(), "the provider's signal is fired");
    }

    #[test]
    fn the_row_key_names_the_folder_and_the_id() {
        let key = row_key(Path::new("/s/images"), 2);
        assert!(key.starts_with(ROW_PREFIX));
        assert!(key.ends_with(":img-2"));
        assert_eq!(key, row_key(Path::new("/s/images"), 2));
        assert_ne!(key, row_key(Path::new("/t/images"), 2));
    }
}
