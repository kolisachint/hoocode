//! The images in progress: their ids, the cap, their task-store rows, and the background run.
//!
//! Every image is a slot: its folder, its id, its call id, its row and its abort. The placeholder
//! always reserves a new slot, so two calls in one batch (or one provider id used twice) get two
//! ids. A run takes the oldest slot of its call that no run has taken yet, and reserves a new one
//! only when there is none. A slot leaves the list when its run ends, so a long session does not
//! grow the list. A folder keeps its highest id, so an id is never handed out twice. The slots are
//! process-wide: a session is its images folder.

use std::collections::BTreeMap;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use hoocode_agent_types::{AgentToolCall, AgentToolResult};
use hoocode_ai_models::{image_model, image_models, ImageModel};
use hoocode_ai_stream::AssistantMessageEventStream;
use hoocode_ai_types::{AbortSignal, AssistantMessage, Content, Model, StopReason, Usage};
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

use crate::errors::{failed_text, from_provider, no_image, sentence, Failure, Reason};
use crate::files::{ensure_dir, format_id, ids_on_disk, images_dir, save_image_free};
use crate::header;
use crate::preflight::Canonical;
use crate::request::{
    build_context, new_session_id, request_options, unique_token, BodyShape, RUN_TIMEOUT,
};
use crate::schema::Action;
use crate::ImageToolOptions;

/// The task-store key prefix of the image rows (`image:<session hash>:img-<n>`).
pub const ROW_PREFIX: &str = "image:";

/// The most characters of a prompt shown as a row title.
const TITLE_MAX: usize = 60;

/// Accepted deviation of the picture's shape from the asked ratio, as a fraction.
const SHAPE_TOLERANCE: f64 = 0.10;

/// One image in progress: its folder, id, call, row and abort. `started` is false from the
/// placeholder until a run takes the slot.
struct Slot {
    dir: PathBuf,
    id: u32,
    call_id: String,
    key: String,
    started: bool,
    abort: AbortSignal,
}

/// The process-wide state: the slots in progress, and the highest id each folder has reserved.
struct State {
    slots: Vec<Slot>,
    highest: BTreeMap<PathBuf, u32>,
}

static STATE: Mutex<State> = Mutex::new(State {
    slots: Vec::new(),
    highest: BTreeMap::new(),
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The reservation a call holds.
#[derive(Clone)]
struct Claim {
    id: u32,
    key: String,
    abort: AbortSignal,
    dir: PathBuf,
}

/// The images of `dir` in progress (reserved or running). The cap counts these.
pub fn running_in(dir: &Path) -> usize {
    state()
        .slots
        .iter()
        .filter(|slot| slot.dir.as_path() == dir)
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

/// Reserves the next id of `dir` (above every file on disk and every id the folder has had) and
/// a slot for it. `started` says whether a run already holds it. Publishes the row when there is
/// a store.
fn reserve(
    call_id: &str,
    dir: &Path,
    prompt: &str,
    model: &str,
    rows: Option<&'static TaskStore>,
    started: bool,
) -> Claim {
    let on_disk = ids_on_disk(dir).into_iter().max().unwrap_or(0);
    let claim = {
        let mut st = state();
        let highest = st.highest.get(dir).copied().unwrap_or(0);
        let id = on_disk.max(highest) + 1;
        st.highest.insert(dir.to_path_buf(), id);
        let key = row_key(dir, id);
        let abort = AbortSignal::new();
        st.slots.push(Slot {
            dir: dir.to_path_buf(),
            id,
            call_id: call_id.to_owned(),
            key: key.clone(),
            started,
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

/// The run of a call takes the oldest slot of its call that no run has taken. It reserves a new
/// slot only when there is none (a call that had no placeholder).
fn take_or_reserve(
    call_id: &str,
    dir: &Path,
    prompt: &str,
    model: &str,
    rows: Option<&'static TaskStore>,
) -> Claim {
    {
        let mut st = state();
        let taken = st
            .slots
            .iter_mut()
            .find(|slot| !slot.started && slot.dir.as_path() == dir && slot.call_id == call_id);
        if let Some(slot) = taken {
            slot.started = true;
            return Claim {
                id: slot.id,
                key: slot.key.clone(),
                abort: slot.abort.clone(),
                dir: slot.dir.clone(),
            };
        }
    }
    reserve(call_id, dir, prompt, model, rows, true)
}

/// Removes the slot of image `id` in `dir` when its run ends. The folder keeps its highest id, so
/// the id is never reused.
fn release(dir: &Path, id: u32) {
    state()
        .slots
        .retain(|slot| !(slot.id == id && slot.dir.as_path() == dir));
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
        match state().slots.iter().find(|slot| slot.key == key) {
            Some(slot) => {
                slot.abort.abort();
                Ok(())
            }
            None => Err("That image is already done.".into()),
        }
    }
}

/// The placeholder of a background call: reserves a new id and row, and says where the file will
/// be. `None` (the loop's generic line) when the call's arguments are not canonical.
pub fn placeholder(
    call: &AgentToolCall,
    ctx: Option<&ToolContext>,
    options: &ImageToolOptions,
) -> Option<String> {
    let canonical = Canonical::from_args(&call.arguments).ok()?;
    let entry = verified_by_key(&canonical.model)?;
    let dir = images_dir(ctx.and_then(|c| c.session_file.as_deref()));
    let claim = reserve(
        &call.id,
        &dir,
        &canonical.prompt,
        &canonical.model,
        options.rows,
        false,
    );
    let path = claim.dir.join(format!(
        "{}.{}",
        format_id(claim.id),
        format_ext(&entry.format)
    ));
    Some(format!(
        "{} started. The file does not exist yet, so do not look for it, read it or wait for it. When it is ready, a message comes to you by itself, even after you end your turn. It will be saved to {}. Do other work that is left, or end your turn now.",
        format_id(claim.id),
        path.display()
    ))
}

/// Frees the run's slot when the run ends, on every path: a result, an error, or a panic
/// (the drop runs while the panic unwinds).
struct Release {
    dir: PathBuf,
    id: u32,
}

impl Drop for Release {
    fn drop(&mut self) {
        release(&self.dir, self.id);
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
        Err(message) => {
            return Err(format!("Image failed: {} Not retried.", sentence(&message)).into())
        }
    };
    let dir = images_dir(ctx.as_ref().and_then(|c| c.session_file.as_deref()));
    let claim = take_or_reserve(
        &call_id,
        &dir,
        &canonical.prompt,
        &canonical.model,
        options.rows,
    );
    let (id, key, rows) = (format_id(claim.id), claim.key.clone(), options.rows);
    let health = options.health.clone();
    let provider = canonical
        .model
        .split_once('/')
        .map_or(canonical.model.as_str(), |(provider, _)| provider)
        .to_owned();
    let outcome = run_blocking(async move {
        let _release = Release {
            dir: claim.dir.clone(),
            id: claim.id,
        };
        generate(&canonical, &claim, signal, &options).await
    });
    match outcome {
        Some(Ok(result)) => {
            health.worked(&provider);
            settle(rows, &key, TaskStatus::Done, None);
            Ok(result)
        }
        Some(Err(failure)) => {
            if failure.reason == Reason::Quota {
                health.limited(&provider, &failure.provider_message);
            }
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
pub(crate) fn run_blocking<T: Send + 'static>(
    future: impl Future<Output = T> + Send + 'static,
) -> Option<T> {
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

/// The failure of a run whose worker stopped (it panicked). `counted` says the provider may
/// already have been asked.
fn stopped(counted: bool) -> Failure {
    let body = if counted {
        "the run stopped unexpectedly. The provider may still have counted it."
    } else {
        "the run stopped unexpectedly."
    };
    Failure::plain(Reason::Error, body)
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
        Some(path) => Some(load_source_off_thread(path.clone(), entry.max_source).await?),
        None => None,
    };
    let ratio = canonical.ratio;
    // A REST endpoint that follows sizes gets the ratio as a field, not in words. A ratio the
    // call did not ask for is never put in words.
    let image_only = model.is_image_only();
    let context = build_context(
        &canonical.prompt,
        ratio.filter(|_| !(canonical.ratio_from_source || image_only && entry.sizes)),
        source.as_ref().map(|s| (s.mime.as_str(), s.data.as_str())),
    );
    let source_size = source.map(|s| (s.width, s.height));

    // The provider sees the child signal: the panel's Abort, the run's signal and the timeout
    // all fire it.
    let child = claim.abort.clone();
    // Stopped before anything was sent (while the source was read, say): send nothing.
    if child.aborted() || signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Err(Failure::plain(
            Reason::Cancelled,
            "cancelled before it was sent. Nothing was generated.",
        ));
    }
    let request = request_options(
        new_session_id(),
        child.clone(),
        BodyShape::new(entry, image_only, ratio, canonical.size),
    );
    let forward = signal.map(|parent| {
        let child = child.clone();
        tokio::spawn(async move {
            parent.cancelled().await;
            child.abort();
        })
    });
    let started = Instant::now();
    let answer = match (options.stream)(model.clone(), context, request) {
        Err(error) => Err(from_provider(&model.provider, &error.to_string())),
        Ok(stream) => await_answer(stream, child, RUN_TIMEOUT).await,
    };
    if let Some(task) = forward {
        task.abort();
    }
    let seconds = started.elapsed().as_secs_f64();
    let message = answer?;
    let mut result = save_answer(&message, &model, canonical, source_size, claim).await?;
    result.details["seconds"] = json!((seconds * 10.0).round() / 10.0);
    // Only what the provider reported: the REST image endpoints leave it empty.
    if message.usage != Usage::default() {
        result.details["usage"] = json!(message.usage);
    }
    Ok(result)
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

/// A source image as the model is sent it, with the size of the original as it is shown.
struct Source {
    mime: String,
    /// Base64.
    data: String,
    width: u32,
    height: u32,
}

/// Reads the source on the tools pool, so the file and the resize do not block an io worker.
async fn load_source_off_thread(path: PathBuf, max_side: Option<u32>) -> Result<Source, Failure> {
    hoocode_runtime::run_blocking(move || load_source(&path, max_side))
        .await
        .unwrap_or_else(|_| Err(stopped(false)))
}

/// Reads the source for the model: the bytes as base64, resized to the defaults (or to
/// the model's longest side) when needed.
fn load_source(path: &Path, max_side: Option<u32>) -> Result<Source, Failure> {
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
    let mut options = ImageResizeOptions::default();
    if let Some(side) = max_side {
        options.max_width = side;
        options.max_height = side;
    }
    let resized = resize_image(&data, Some(mime), options).ok_or_else(|| {
        Failure::plain(
            Reason::Error,
            "the source image could not be prepared for the model.",
        )
    })?;
    Ok(Source {
        mime: resized.mime_type,
        data: resized.data,
        width: resized.original_width,
        height: resized.original_height,
    })
}

/// Takes the first image of the answer, saves it on the tools pool, and makes the result.
async fn save_answer(
    message: &AssistantMessage,
    model: &Model,
    canonical: &Canonical,
    source_size: Option<(u32, u32)>,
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
    let data = message.content.iter().find_map(|block| match block {
        Content::Image(image) => Some(image.data.clone()),
        _ => None,
    });
    let Some(data) = data else {
        let said: String = message
            .content
            .iter()
            .filter_map(|block| match block {
                Content::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        return Err(no_image(
            &model.provider,
            message.diagnostics.as_deref().unwrap_or_default(),
            &said,
        ));
    };
    let (canonical, claim) = (canonical.clone(), claim.clone());
    hoocode_runtime::run_blocking(move || write_answer(&data, &canonical, source_size, &claim))
        .await
        .unwrap_or_else(|_| Err(stopped(true)))
}

/// Decodes the answer's image, checks it, saves it, and makes the result. Runs on the tools pool.
fn write_answer(
    data: &str,
    canonical: &Canonical,
    source_size: Option<(u32, u32)>,
    claim: &Claim,
) -> Result<AgentToolResult, Failure> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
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
            format!("{} The provider may still have counted it.", sentence(&e)),
        )
    })?;
    // The name reserved at the placeholder may be taken by now: the image still gets saved,
    // under the next free id, and the result names that id.
    let (saved, path) =
        save_image_free(&claim.dir, claim.id, ext, &bytes, &unique_token()).map_err(|e| {
            Failure::plain(
                Reason::Error,
                format!(
                    "the image was made but could not be saved. {} The provider may still have counted it.",
                    sentence(&e)
                ),
            )
        })?;

    let label = format_id(saved);
    let mut text = format!(
        "{label} done. Saved to {} ({width}\u{d7}{height}, {}). Read it once to check it against the request, then tell the user the path and anything that is wrong. If you cannot view images, say it was not checked. Do not make another unless the user asks.",
        path.display(),
        canonical.model
    );
    if saved != claim.id {
        text.push_str(&format!(
            " {} was taken, so the image is {label}.",
            format_id(claim.id)
        ));
    }
    if let Some(note) = shape_note((width, height), canonical, source_size) {
        text.push_str(&note);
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

/// What the result says when the picture has another shape than it should: the ratio the call
/// asked for, else (for an edit) the shape of the source.
fn shape_note(
    size: (u32, u32),
    canonical: &Canonical,
    source_size: Option<(u32, u32)>,
) -> Option<String> {
    if let Some(asked) = canonical.ratio.filter(|_| !canonical.ratio_from_source) {
        return shape_is_off(size, asked.value()).then(|| {
            format!(
                " Asked for {}; the model chose another shape.",
                asked.label()
            )
        });
    }
    let (width, height) = source_size?;
    if !shape_is_off(size, f64::from(width) / f64::from(height)) {
        return None;
    }
    let why = match canonical.ratio {
        Some(closest) if !shape_is_off(size, closest.value()) => {
            format!("{} is the closest one the tool has", closest.label())
        }
        _ => "the model chose it".to_owned(),
    };
    Some(format!(
        " The source is {width}\u{d7}{height}, so the result has another shape: {why}. Tell the user."
    ))
}

/// Whether the picture's shape is more than [`SHAPE_TOLERANCE`] away from `wanted` (width over
/// height).
fn shape_is_off((width, height): (u32, u32), wanted: f64) -> bool {
    let actual = f64::from(width) / f64::from(height);
    ((actual - wanted) / wanted).abs() > SHAPE_TOLERANCE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::AspectRatio;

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
        assert!(!shape_is_off((1024, 1820), AspectRatio::Tall916.value()));
        assert!(shape_is_off((1024, 1024), AspectRatio::Tall916.value()));
        assert!(!shape_is_off((1024, 1024), AspectRatio::Square.value()));
    }

    #[test]
    fn an_edit_that_lost_the_source_shape_says_so_and_never_claims_a_request() {
        let edit = |ratio: Option<AspectRatio>, ratio_from_source: bool| Canonical {
            action: Action::Edit,
            prompt: "x".into(),
            source: Some("/p/a.png".into()),
            ratio,
            ratio_from_source,
            size: None,
            model: "p/m".into(),
        };
        let wide = Some((1312, 736));
        let inferred = edit(Some(AspectRatio::Wide169), true);
        assert_eq!(shape_note((1312, 736), &inferred, wide), None);
        assert_eq!(
            shape_note((1024, 1024), &inferred, wide).as_deref(),
            Some(" The source is 1312\u{d7}736, so the result has another shape: the model chose it. Tell the user.")
        );
        // A 3:1 source has no close ratio: the reshape is said, with its reason.
        assert_eq!(
            shape_note((1312, 736), &inferred, Some((3000, 1000))).as_deref(),
            Some(" The source is 3000\u{d7}1000, so the result has another shape: 16:9 is the closest one the tool has. Tell the user.")
        );
        // No ratio was sent at all: the source is still compared.
        assert!(shape_note((1024, 1024), &edit(None, false), wide).is_some());
        // An asked ratio is compared with the request only.
        let asked = edit(Some(AspectRatio::Square), false);
        assert_eq!(shape_note((1024, 1024), &asked, wide), None);
        assert_eq!(
            shape_note((1312, 736), &asked, wide).as_deref(),
            Some(" Asked for 1:1; the model chose another shape.")
        );
        // A create has no source.
        assert_eq!(shape_note((1312, 736), &edit(None, false), None), None);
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
