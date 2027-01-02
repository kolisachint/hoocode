//! The videos in progress and the background run: record, create once, poll, download, save.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use hoocode_agent_types::{AgentToolCall, AgentToolResult};
use hoocode_ai_types::{
    AbortSignal, Content, Model, SignedUrl, VideoError, VideoRequest, VideoSource, VideoState,
};
use hoocode_code_media::detect_supported_image_mime_type;
use hoocode_code_task_store::{
    ActionNotifier, CreateTaskOptions, RowAction, RowActions, TaskPatch, TaskSource, TaskStatus,
    TaskStore,
};
use hoocode_code_tool_api::{ToolContext, ToolError};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::record::{self, format_id, Record, State};
use super::VideoToolOptions;
use crate::errors::{classify, sentence, Reason};
use crate::files::{ensure_dir, save_free};
use crate::manager::run_blocking;
use crate::request::unique_token;

/// The task-store key prefix of the video rows (`video:<session hash>:vid-<n>`).
pub const ROW_PREFIX: &str = "video:";

/// The most characters of a prompt shown as a row title.
const TITLE_MAX: usize = 60;

/// How often a finished job's file is asked for again.
const DOWNLOAD_TRIES: u32 = 3;

/// One video in progress. `started` is false from the placeholder until a run takes the slot.
struct Slot {
    serial: u64,
    dir: PathBuf,
    id: u32,
    call_id: String,
    key: String,
    started: bool,
    abort: AbortSignal,
}

struct Slots {
    slots: Vec<Slot>,
    /// The highest id each folder has reserved, so one is never handed out twice.
    highest: BTreeMap<PathBuf, u32>,
    serial: u64,
}

static SLOTS: Mutex<Slots> = Mutex::new(Slots {
    slots: Vec::new(),
    highest: BTreeMap::new(),
    serial: 0,
});

fn slots() -> MutexGuard<'static, Slots> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct Claim {
    serial: u64,
    /// Another video of the folder was running when this run started: one at a time.
    blocked: bool,
    dir: PathBuf,
    id: u32,
    key: String,
    abort: AbortSignal,
}

impl Slot {
    fn claim(&self) -> Claim {
        Claim {
            serial: self.serial,
            blocked: false,
            dir: self.dir.clone(),
            id: self.id,
            key: self.key.clone(),
            abort: self.abort.clone(),
        }
    }
}

/// The videos of `dir` reserved or running.
pub fn running_in(dir: &Path) -> usize {
    slots().slots.iter().filter(|s| s.dir == dir).count()
}

pub fn is_running(dir: &Path, id: u32) -> bool {
    slots().slots.iter().any(|s| s.dir == dir && s.id == id)
}

fn row_key(dir: &Path, id: u32) -> String {
    let mut hasher = DefaultHasher::new();
    dir.hash(&mut hasher);
    format!("{ROW_PREFIX}{:x}:{}", hasher.finish(), format_id(id))
}

/// A slot for `id`, or for the next new id of `dir`. A slot that starts now is `blocked` when
/// another one of the folder is already running.
fn reserve(call_id: &str, dir: &Path, id: Option<u32>, started: bool) -> Claim {
    let on_disk = record::ids_on_disk(dir).into_iter().max().unwrap_or(0);
    let mut state = slots();
    let highest = state.highest.get(dir).copied().unwrap_or(0);
    let id = id.unwrap_or_else(|| on_disk.max(highest) + 1);
    state.highest.insert(dir.to_path_buf(), highest.max(id));
    let blocked = started && state.slots.iter().any(|s| s.started && s.dir == dir);
    state.serial += 1;
    let slot = Slot {
        serial: state.serial,
        dir: dir.to_path_buf(),
        id,
        call_id: call_id.to_owned(),
        key: row_key(dir, id),
        started: started && !blocked,
        abort: AbortSignal::new(),
    };
    let claim = Claim {
        blocked,
        ..slot.claim()
    };
    state.slots.push(slot);
    claim
}

/// The slot the placeholder made for this call, marked as running (or `blocked`).
fn take(call_id: &str, dir: &Path) -> Option<Claim> {
    let mut state = slots();
    let blocked = state.slots.iter().any(|s| s.started && s.dir == dir);
    state
        .slots
        .iter_mut()
        .find(|s| !s.started && s.dir == dir && s.call_id == call_id)
        .map(|slot| {
            slot.started = !blocked;
            Claim {
                blocked,
                ..slot.claim()
            }
        })
}

/// Frees the run's slot when the run ends, on every path.
struct Release {
    serial: u64,
}

impl Drop for Release {
    fn drop(&mut self) {
        slots().slots.retain(|s| s.serial != self.serial);
    }
}

fn short_title(prompt: &str) -> String {
    let first = prompt.trim().lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return "(video)".into();
    }
    if first.chars().count() > TITLE_MAX {
        let head: String = first.chars().take(TITLE_MAX - 1).collect();
        format!("{head}\u{2026}")
    } else {
        first.to_owned()
    }
}

fn publish_start(store: &TaskStore, key: &str, call: &str, title: &str, model: &str) {
    store.upsert_keyed(
        key,
        title,
        CreateTaskOptions {
            source: Some(TaskSource::Video),
            key: Some(key.to_owned()),
            subagent_mode: Some(model.to_owned()),
            call: Some(call.to_owned()),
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

/// The panel's stop on a video row: stops the run. The job at the provider goes on.
pub struct VideoRows;

impl RowActions for VideoRows {
    fn perform(&self, key: &str, action: RowAction, _notify: ActionNotifier) -> Result<(), String> {
        if action != RowAction::Abort {
            return Err("Only a video row can be stopped.".into());
        }
        match slots().slots.iter().find(|s| s.key == key) {
            Some(slot) => {
                slot.abort.abort();
                Ok(())
            }
            None => Err("That video is already done.".into()),
        }
    }
}

fn text_of(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// What the canonical arguments ask for.
enum Task {
    Create(Box<Create>),
    Resume(u32),
}

#[derive(Clone)]
struct Create {
    prompt: String,
    seconds: u32,
    resolution: String,
    aspect_ratio: Option<String>,
    source: Option<PathBuf>,
    /// What `source` held when the user approved.
    source_hash: Option<String>,
    /// `provider/id`, as approved.
    model: String,
}

fn task_of(args: &Value) -> Option<Task> {
    match args.get("action").and_then(Value::as_str)? {
        "resume" => record::id_number(&text_of(args, "video")?).map(Task::Resume),
        "create" => Some(Task::Create(Box::new(Create {
            prompt: text_of(args, "prompt")?,
            seconds: u32::try_from(args.get("seconds")?.as_u64()?).ok()?,
            resolution: text_of(args, "resolution")?,
            aspect_ratio: text_of(args, "aspect_ratio"),
            source: text_of(args, "source_image").map(PathBuf::from),
            source_hash: text_of(args, "source_hash"),
            model: text_of(args, "model")?,
        }))),
        _ => None,
    }
}

/// The placeholder of a background call: reserves the id and the row.
pub fn placeholder(
    call: &AgentToolCall,
    ctx: Option<&ToolContext>,
    options: &VideoToolOptions,
) -> Option<String> {
    let task = task_of(&call.arguments)?;
    let dir = record::videos_dir(ctx.and_then(|c| c.session_file.as_deref()));
    let model = text_of(&call.arguments, "model")?;
    let resuming = matches!(task, Task::Resume(_));
    let (claim, title) = match task {
        Task::Create(create) => (
            reserve(&call.id, &dir, None, false),
            short_title(&create.prompt),
        ),
        Task::Resume(n) => {
            let job = Record::read(&dir, n)?;
            (
                reserve(&call.id, &dir, Some(n), false),
                short_title(&job.prompt),
            )
        }
    };
    if let Some(store) = options.rows {
        publish_start(store, &claim.key, &call.id, &title, &model);
    }
    let id = format_id(claim.id);
    let path = claim.dir.join(format!("{id}.mp4"));
    if resuming {
        return Some(format!(
            "{id}: fetching a video that is already paid for; nothing new is charged. A message comes to you by itself when it is saved to {}, even after you end your turn. Do not look for the file or wait for it.",
            path.display()
        ));
    }
    Some(format!(
        "{id} started. A video takes a minute or more; the file does not exist yet, so do not look for it or wait for it. A message comes to you by itself when it is ready, even after you end your turn. It will be saved to {}. Never create it again: if the run stops, use action \"resume\" with video \"{id}\". Do other work that is left, or end your turn now.",
        path.display()
    ))
}

/// How a run ended without a file.
struct Failure {
    status: TaskStatus,
    note: &'static str,
    /// What the model reads after the id.
    text: String,
}

/// Failed for good: nothing to fetch later.
fn failed(note: &'static str, body: &str) -> Failure {
    Failure {
        status: TaskStatus::Failed,
        note,
        text: format!("failed: {} Not retried.", sentence(body)),
    }
}

/// Stopped waiting for a job that exists and is charged. It can be resumed.
fn stopped_waiting(status: TaskStatus, job: &Record, id: &str, why: &str) -> Failure {
    let charged = match &job.cost {
        Some(cost) => format!("you were charged {cost}"),
        None => "it was charged".into(),
    };
    if job.unsaved {
        return Failure {
            status,
            note: "stopped; job id not saved",
            text: format!(
                "stopped: {} The job continues at the provider and {charged}. Its job id could not be saved, so it cannot be resumed: the job id is {}. Tell the user to get it from their Magic Hour library. Do not create it again.",
                sentence(why),
                job.job_id.as_deref().unwrap_or("unknown")
            ),
        };
    }
    Failure {
        status,
        note: "stopped waiting; can resume",
        text: format!(
            "stopped: {} The job continues at the provider and {charged}. To fetch it, call Video with action \"resume\" and video \"{id}\". Do not create it again.",
            sentence(why)
        ),
    }
}

/// The `execute` of a background call. It blocks until the video is saved or the run stops.
pub fn execute(
    call_id: String,
    args: Value,
    signal: Option<AbortSignal>,
    ctx: Option<ToolContext>,
    options: VideoToolOptions,
) -> Result<AgentToolResult, ToolError> {
    let Some(task) = task_of(&args) else {
        return Err("Video failed: the call has no checked arguments. Not retried.".into());
    };
    let dir = record::videos_dir(ctx.as_ref().and_then(|c| c.session_file.as_deref()));
    let claim = take(&call_id, &dir).unwrap_or_else(|| {
        let n = match &task {
            Task::Create(_) => None,
            // A job another run is waiting for gets a slot of its own, which is blocked.
            Task::Resume(n) => Some(*n).filter(|n| !is_running(&dir, *n)),
        };
        reserve(&call_id, &dir, n, true)
    });
    let release = Release {
        serial: claim.serial,
    };
    if let Some(store) = options.rows {
        if store.find_keyed(&claim.key).is_none() {
            let model = text_of(&args, "model").unwrap_or_default();
            publish_start(store, &claim.key, &call_id, "(video)", &model);
        }
    }
    let (id, key, rows) = (format_id(claim.id), claim.key.clone(), options.rows);
    let outcome = run_blocking(async move {
        let _release = release;
        // The panel's stop, the run's signal: both fire the slot's signal.
        let forward = signal.map(|parent| {
            let child = claim.abort.clone();
            if parent.aborted() {
                child.abort();
            }
            tokio::spawn(async move {
                parent.cancelled().await;
                child.abort();
            })
        });
        let done = run(task, &claim, &options).await;
        if let Some(forward) = forward {
            forward.abort();
        }
        done
    });
    let (status, note, result) = match outcome {
        Some(Ok(result)) => (TaskStatus::Done, None, Ok(result)),
        Some(Err(failure)) => (
            failure.status,
            Some(failure.note.to_owned()),
            Err(format!("{id} {}", failure.text).into()),
        ),
        None => (
            TaskStatus::Failed,
            Some("stopped unexpectedly".to_owned()),
            Err(format!(
                "{id} failed: the run stopped unexpectedly. The video may have been charged. Do not create it again; try action \"resume\" with video \"{id}\"."
            )
            .into()),
        ),
    };
    if let Some(store) = rows {
        publish_end(store, &key, status, note);
    }
    result
}

async fn run(
    task: Task,
    claim: &Claim,
    options: &VideoToolOptions,
) -> Result<AgentToolResult, Failure> {
    if claim.blocked {
        return Err(failed(
            "another video is running",
            "one video is made at a time, and another is running. Nothing was sent",
        ));
    }
    match task {
        Task::Create(create) => {
            let (model, job) = create_job(*create, claim, options).await?;
            wait(model, job, claim, options).await
        }
        Task::Resume(n) => {
            let id = format_id(n);
            let job = Record::read(&claim.dir, n)
                .filter(|j| n == claim.id && j.state == State::Created && j.job_id.is_some())
                .ok_or_else(|| {
                    failed(
                        "nothing to resume",
                        &format!("{id} has no job to fetch, or it is already being fetched"),
                    )
                })?;
            let model = (options.find_model)(&job.provider, &job.model)
                .map_err(|message| stopped_waiting(TaskStatus::Failed, &job, &id, &message))?;
            wait(model, job, claim, options).await
        }
    }
}

fn read_source(path: &Path, approved: Option<&str>) -> Result<VideoSource, String> {
    let shown = path.display().to_string();
    let media_type =
        crate::files::check_source_file(path, &shown, super::preflight::MAX_SOURCE_BYTES)?;
    let bytes =
        std::fs::read(path).map_err(|e| format!("the source image could not be read: {e}"))?;
    if approved != Some(super::preflight::content_hash(&bytes).as_str())
        || detect_supported_image_mime_type(&bytes) != Some(media_type)
    {
        return Err(
            "the source image changed after approval, so it was not uploaded. Nothing was sent. Ask the user to approve the call again"
                .into(),
        );
    }
    Ok(VideoSource {
        bytes,
        media_type: media_type.into(),
    })
}

fn cancelled_unsent() -> Failure {
    Failure {
        status: TaskStatus::Cancelled,
        note: "cancelled",
        text: "failed: cancelled before it was sent. Nothing was generated or charged.".into(),
    }
}

/// Records the job, sends the one create call, and records its id.
async fn create_job(
    create: Create,
    claim: &Claim,
    options: &VideoToolOptions,
) -> Result<(Model, Record), Failure> {
    // The model the user approved must still be the one picked now.
    let model = (options.resolve_model)().map_err(|m| failed("no video model", &m))?;
    let key = format!("{}/{}", model.provider, model.id);
    if key != create.model {
        return Err(failed(
            "model changed",
            &format!(
                "the video model changed after approval (was {}, now {key}). Nothing was sent",
                create.model
            ),
        ));
    }
    let source = match create.source.clone() {
        None => None,
        Some(path) => Some(
            hoocode_runtime::run_blocking(move || {
                read_source(&path, create.source_hash.as_deref())
            })
            .await
            .map_err(|_| failed("source not read", "the source image could not be read"))?
            .map_err(|m| failed("source not read", &m))?,
        ),
    };
    if claim.abort.aborted() {
        return Err(cancelled_unsent());
    }

    let id = format_id(claim.id);
    let mut job = Record {
        state: State::Creating,
        idempotency_key: format!("hoocode-{}", unique_token()),
        provider: model.provider.clone(),
        model: model.id.clone(),
        prompt: create.prompt.clone(),
        seconds: create.seconds,
        resolution: create.resolution.clone(),
        aspect_ratio: create.aspect_ratio.clone(),
        source_image: create
            .source
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        job_id: None,
        cost: None,
        file: None,
        undeliverable: false,
        unsaved: false,
    };
    // Nothing is sent unless the record is on disk.
    ensure_dir(&claim.dir)
        .and_then(|()| job.create(&claim.dir, claim.id))
        .map_err(|e| failed("not sent", &format!("{e}. Nothing was sent")))?;

    let request = VideoRequest {
        name: format!("hoocode {id}"),
        prompt: create.prompt,
        seconds: create.seconds,
        resolution: create.resolution,
        aspect_ratio: create.aspect_ratio,
        source,
        idempotency_key: job.idempotency_key.clone(),
    };
    // Not raced against the abort: the reply holds the job id.
    match options
        .backend
        .create(model.clone(), request, claim.abort.clone())
        .await
    {
        Ok(created) => {
            job.state = State::Created;
            job.job_id = Some(created.id);
            job.cost = created.cost.map(|c| c.to_string());
            // A failed write keeps the run going: the file can still be fetched now, and
            // whatever this run says names the job id.
            job.unsaved = job.update(&claim.dir, claim.id).is_err();
            Ok((model, job))
        }
        Err(error) if error.may_have_created => Err(failed(
            "create not confirmed",
            &format!(
                "{} It may have been charged: the provider may have accepted the job but sent no job id, so it cannot be resumed. Tell the user to check their Magic Hour library, and create again only if they ask",
                sentence(&error.message)
            ),
        )),
        Err(error) => {
            job.state = State::Failed;
            let _ = job.update(&claim.dir, claim.id);
            if error.cancelled {
                return Err(cancelled_unsent());
            }
            Err(refused(&model.provider, &error))
        }
    }
}

/// The provider did not make the job.
fn refused(provider: &str, error: &VideoError) -> Failure {
    let message = sentence(&error.message);
    let (note, body) = match classify(&error.message) {
        Reason::Quota => (
            "quota or credit",
            format!("not enough credit, or rate limited. Do not try again now; tell the user. Provider message: {message}"),
        ),
        Reason::Login => (
            "login refused",
            format!("the login for {provider} was refused. Ask the user to run /login. Provider message: {message}"),
        ),
        Reason::Policy => (
            "refused by the provider",
            format!("the provider refused this prompt. Do not send it again or reword it to get around the refusal; tell the user. Provider message: {message}"),
        ),
        _ => ("request failed", message),
    };
    failed(note, &format!("{body} No video was made"))
}

/// Polls until the job ends, then saves the file.
async fn wait(
    model: Model,
    mut job: Record,
    claim: &Claim,
    options: &VideoToolOptions,
) -> Result<AgentToolResult, Failure> {
    let id = format_id(claim.id);
    let job_id = job.job_id.clone().unwrap_or_default();
    let timing = options.timing;
    let deadline = Instant::now() + timing.wait;
    let mut pause = timing.first_poll;
    let mut downloads = 0;
    let mut last_error = String::new();
    // Once the provider said the job is complete, it no longer "continues".
    let mut complete = false;
    let stop_text = |complete: bool, status: TaskStatus, job: &Record, why: &str| {
        if complete {
            undelivered(status, job, &id, why, true)
        } else {
            stopped_waiting(status, job, &id, why)
        }
    };
    loop {
        let stop = tokio::select! {
            biased;
            _ = claim.abort.cancelled() => Some(TaskStatus::Cancelled),
            _ = tokio::time::sleep(pause) => None,
        };
        if let Some(status) = stop {
            return Err(stop_text(complete, status, &job, "the wait was cancelled"));
        }
        if Instant::now() >= deadline {
            let mut why = if complete {
                "the download did not work in time".to_string()
            } else {
                format!(
                    "the video did not finish in {} seconds",
                    timing.wait.as_secs()
                )
            };
            if !last_error.is_empty() {
                why.push_str(&format!(" (last error: {last_error})"));
            }
            return Err(stop_text(complete, TaskStatus::Failed, &job, &why));
        }
        pause = (pause + timing.first_poll / 2).min(timing.max_poll);
        let poll = tokio::select! {
            biased;
            _ = claim.abort.cancelled() => {
                return Err(stop_text(complete, TaskStatus::Cancelled, &job, "the wait was cancelled"));
            }
            poll = tokio::time::timeout_at(deadline, options.backend.poll(model.clone(), job_id.clone())) => poll,
        };
        let poll = match poll {
            Err(_) => continue,
            Ok(Err(error)) if error.transient => {
                last_error = error.message;
                continue;
            }
            Ok(Err(error)) => {
                return Err(stop_text(
                    complete,
                    TaskStatus::Failed,
                    &job,
                    &error.message,
                ))
            }
            Ok(Ok(poll)) => poll,
        };
        if let Some(cost) = poll.cost {
            job.cost = Some(cost.to_string());
        }
        let url = match poll.state {
            VideoState::Queued | VideoState::Rendering => continue,
            VideoState::Complete { url } => url,
            VideoState::Failed(said) => {
                return Err(ended(job, claim, "the provider could not make it", &said))
            }
            VideoState::Canceled => {
                return Err(ended(job, claim, "the provider canceled the job", ""))
            }
        };
        complete = true;
        match fetch(url, claim, options).await {
            Ok(bytes) => return save(bytes, job, claim).await,
            Err(None) => {
                return Err(undelivered(
                    TaskStatus::Cancelled,
                    &job,
                    &id,
                    "the download was cancelled",
                    true,
                ))
            }
            Err(Some(error)) => {
                downloads += 1;
                if !error.transient {
                    job.undeliverable = true;
                    let _ = job.update(&claim.dir, claim.id);
                }
                if downloads >= DOWNLOAD_TRIES || !error.transient {
                    return Err(undelivered(
                        TaskStatus::Failed,
                        &job,
                        &id,
                        &error.message,
                        error.transient,
                    ));
                }
                last_error = error.message;
            }
        }
    }
}

/// The video is finished and charged, and its file is not here. `resume` helps only when a
/// later try can work.
fn undelivered(status: TaskStatus, job: &Record, id: &str, why: &str, resume: bool) -> Failure {
    let charged = match &job.cost {
        Some(cost) => format!("You were charged {cost}."),
        None => "It was charged.".into(),
    };
    let next = match (&job.job_id, job.unsaved, resume) {
        (job_id, true, _) => format!(
            "Its job id could not be saved, so it cannot be resumed: the job id is {}. Get it from your Magic Hour library.",
            job_id.as_deref().unwrap_or("unknown")
        ),
        (_, false, true) => format!(
            "To fetch it, call Video with action \"resume\" and video \"{id}\"."
        ),
        (_, false, false) => {
            "Resume will not help: tell the user to get it from their Magic Hour library.".into()
        }
    };
    Failure {
        status,
        note: "finished; not downloaded",
        text: format!(
            "stopped: the video is finished but could not be downloaded: {} {charged} {next} Do not create it again.",
            sentence(why)
        ),
    }
}

/// The provider ended the job without a file.
fn ended(mut job: Record, claim: &Claim, what: &str, said: &str) -> Failure {
    job.state = State::Failed;
    let _ = job.update(&claim.dir, claim.id);
    let mut body = what.to_owned();
    if !said.is_empty() {
        body.push_str(&format!(": {said}"));
    }
    let mut body = sentence(&body);
    if let Some(cost) = &job.cost {
        body.push_str(&format!(" It is charged {cost} now."));
    }
    failed("provider error", &body)
}

/// The file's bytes. `Err(None)` when the run was stopped.
async fn fetch(
    url: SignedUrl,
    claim: &Claim,
    options: &VideoToolOptions,
) -> Result<Vec<u8>, Option<VideoError>> {
    tokio::select! {
        biased;
        _ = claim.abort.cancelled() => Err(None),
        bytes = options.backend.download(url) => bytes.map_err(Some),
    }
}

/// Checks and saves the file, then makes the result.
async fn save(bytes: Vec<u8>, job: Record, claim: &Claim) -> Result<AgentToolResult, Failure> {
    let (claim, id) = (claim.clone(), format_id(claim.id));
    let fallback = undelivered(
        TaskStatus::Failed,
        &job,
        &id,
        "the file could not be saved",
        true,
    );
    hoocode_runtime::run_blocking(move || write_video(&bytes, job, &claim))
        .await
        .unwrap_or_else(|_| Err(fallback))
}

fn write_video(bytes: &[u8], mut job: Record, claim: &Claim) -> Result<AgentToolResult, Failure> {
    let id = format_id(claim.id);
    let stop = |job: &Record, why: &str| undelivered(TaskStatus::Failed, job, &id, why, true);
    // An MP4 starts with a box whose type is `ftyp`.
    if bytes.get(4..8) != Some(b"ftyp".as_slice()) {
        return Err(stop(&job, "the provider's file is not an MP4 video"));
    }
    let (_, path) = ensure_dir(&claim.dir)
        .and_then(|()| save_free(&claim.dir, "vid-", claim.id, "mp4", bytes, &unique_token()))
        .map_err(|e| stop(&job, &format!("the video could not be saved: {e}")))?;
    job.state = State::Saved;
    job.file = Some(path.to_string_lossy().into_owned());
    let _ = job.update(&claim.dir, claim.id);

    let size = bytes.len() as f64 / (1024.0 * 1024.0);
    let charged = match &job.cost {
        Some(cost) => format!(" Charged {cost}."),
        None => String::new(),
    };
    let mut text = format!(
        "{id} done. Saved to {} ({} s requested, {}, {size:.1} MB, {}/{}).{charged} You cannot view it; tell the user the path.",
        path.display(),
        job.seconds,
        job.resolution,
        job.provider,
        job.model,
    );
    if job.unsaved {
        text.push_str(&format!(
            " The job record could not be updated; the provider job id is {}.",
            job.job_id.as_deref().unwrap_or("unknown")
        ));
    }
    Ok(AgentToolResult {
        content: vec![Content::text(text)],
        details: json!({
            "videoId": id,
            "path": path.to_string_lossy(),
            "seconds": job.seconds,
            "model": format!("{}/{}", job.provider, job.model),
            "cost": job.cost,
        }),
        terminate: false,
    })
}
