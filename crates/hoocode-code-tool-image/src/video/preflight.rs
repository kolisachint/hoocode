//! Preflight: every check on a `Video` call before the user is asked, and the free estimate the
//! approval card shows. The result is the canonical arguments the gate shows and the run uses.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hoocode_ai_models::{video_model, VideoModel};
use hoocode_ai_types::{Model, VideoRequest};
use hoocode_code_tool_api::{resolve_read_path, ToolContext};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::record::{self, Record, State};
use super::schema::{BAD_ACTION, BAD_SECONDS, PARAMS};
use super::{run, VideoToolOptions, MAX_RUNNING};
use crate::files::{check_source_file, find_image_file, id_number, images_dir, newest_ids};
use crate::schema::unknown_keys_of;

/// The longest prompt sent.
const PROMPT_MAX_CHARS: usize = 2000;

/// The largest source image: it is uploaded as it is.
pub(super) const MAX_SOURCE_BYTES: u64 = 20 * 1024 * 1024;

/// The length of a video when the call names none.
pub const DEFAULT_SECONDS: u32 = 5;

/// How long the approval waits for the estimate before it says the cost is unknown.
const ESTIMATE_TIMEOUT: Duration = Duration::from_secs(3);

fn unknown_fix(key: &str) -> String {
    match key.to_ascii_lowercase().as_str() {
        "duration" | "length" | "duration_seconds" | "end_seconds" => "Use seconds.".into(),
        "path" | "image" | "images" | "source" | "input_image" => "Use source_image.".into(),
        "id" | "job_id" => "Use video, with action \"resume\".".into(),
        "resolution" | "size" | "width" | "height" | "quality" => "The resolution is fixed.".into(),
        "audio" | "sound" => "The video has no sound.".into(),
        "model" => "The user picks the model.".into(),
        "style" => "Put it in the prompt.".into(),
        "n" | "count" => "One video per call.".into(),
        _ => format!("Valid parameters: {}.", PARAMS.join(", ")),
    }
}

fn text_of<'a>(object: &'a Map<String, Value>, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn busy() -> String {
    "A video is already being made. Wait for its result message, then try again.".into()
}

/// The canonical arguments, or every problem with its fix. A create gives `action`, `prompt`,
/// `seconds`, `resolution`, `model`, `aspect_ratio` or `source_image`, and `estimate` when the
/// provider gave one. A resume gives `action`, `video` and `model`.
pub fn preflight(
    args: Value,
    ctx: Option<&ToolContext>,
    options: &VideoToolOptions,
) -> Result<Value, String> {
    let empty = Map::new();
    let object = args.as_object().unwrap_or(&empty);
    let session = ctx.and_then(|c| c.session_file.as_deref());
    let mut problems: Vec<String> = unknown_keys_of(object, &PARAMS)
        .into_iter()
        .map(|key| format!("Unknown parameter \"{key}\". {}", unknown_fix(&key)))
        .collect();
    if object.contains_key(BAD_ACTION) {
        problems.push("action must be \"create\" or \"resume\".".into());
        return Err(problems.join("\n"));
    }
    let videos = record::videos_dir(session);
    if text_of(object, "action") == "resume" {
        return resume(object, &videos, options, problems);
    }

    let cwd = ctx
        .and_then(|c| c.cwd.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let prompt = text_of(object, "prompt");
    if prompt.is_empty() {
        problems.push("prompt is empty. Describe the video.".into());
    } else if prompt.chars().count() > PROMPT_MAX_CHARS {
        problems.push(format!(
            "prompt is {} characters. The limit is {PROMPT_MAX_CHARS}. Shorten it and send again.",
            prompt.chars().count()
        ));
    }
    if !text_of(object, "video").is_empty() {
        problems.push("create does not take video. To fetch one, use action: \"resume\".".into());
    }

    let source_raw = text_of(object, "source_image");
    let mut source = None;
    if !source_raw.is_empty() {
        match resolve_source(source_raw, &images_dir(session), &cwd) {
            Ok(found) => source = Some(found),
            Err(message) => problems.push(message),
        }
    }

    let model = match tagged(options) {
        Ok(found) => Some(found),
        Err(message) => {
            problems.push(message);
            None
        }
    };

    let mut seconds = object
        .get("seconds")
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    let mut ratio = text_of(object, "aspect_ratio").to_owned();
    if let Some((model, entry)) = &model {
        let key = format!("{}/{}", model.provider, model.id);
        if let Some(refused) = object.get(BAD_SECONDS).and_then(Value::as_str) {
            problems.push(format!(
                "seconds \"{refused}\" is not a whole number. Use 1 to {}.",
                entry.max_seconds
            ));
        } else {
            let asked = *seconds.get_or_insert(DEFAULT_SECONDS.min(entry.max_seconds));
            if asked == 0 || asked > entry.max_seconds {
                problems.push(format!(
                    "seconds must be 1 to {}. Got {asked}.",
                    entry.max_seconds
                ));
            }
        }
        if !source_raw.is_empty() {
            if !entry.from_image {
                problems.push(format!(
                    "{key} is not verified for image-to-video. Leave source_image out."
                ));
            }
            if !ratio.is_empty() {
                problems.push(
                    "With source_image the video takes the picture's shape. Leave aspect_ratio out."
                        .into(),
                );
            }
        } else if ratio.is_empty() {
            ratio = entry.ratios.first().cloned().unwrap_or_default();
        } else if !entry.ratios.contains(&ratio) {
            problems.push(format!(
                "aspect_ratio \"{ratio}\" is not verified for {key}. Use {}.",
                entry.ratios.join(" or ")
            ));
        }
    }

    if run::running_in(&videos) >= MAX_RUNNING {
        problems.push(busy());
    }
    let (Some((model, entry)), true) = (model, problems.is_empty()) else {
        return Err(problems.join("\n"));
    };
    let seconds = seconds.unwrap_or(DEFAULT_SECONDS);
    let aspect_ratio = source.is_none().then_some(ratio);

    let mut canonical = Map::new();
    canonical.insert("action".into(), json!("create"));
    canonical.insert("prompt".into(), json!(prompt));
    canonical.insert("seconds".into(), json!(seconds));
    canonical.insert("resolution".into(), json!(entry.resolution));
    canonical.insert(
        "model".into(),
        json!(format!("{}/{}", model.provider, model.id)),
    );
    if let Some(ratio) = &aspect_ratio {
        canonical.insert("aspect_ratio".into(), json!(ratio));
    }
    if let Some((path, hash)) = &source {
        canonical.insert("source_image".into(), json!(path.to_string_lossy()));
        canonical.insert("source_hash".into(), json!(hash));
    }
    let request = VideoRequest {
        name: "hoocode".into(),
        prompt: prompt.to_owned(),
        seconds,
        resolution: entry.resolution.clone(),
        aspect_ratio,
        source: None,
        idempotency_key: String::new(),
    };
    if let Some(cost) = estimate(options, model, request, source.is_some()) {
        canonical.insert("estimate".into(), json!(cost));
    }
    Ok(Value::Object(canonical))
}

/// The tagged model and its verified entry.
fn tagged(options: &VideoToolOptions) -> Result<(Model, &'static VideoModel), String> {
    let model = (options.resolve_model)()?;
    let entry = video_model(&model.provider, &model.id).ok_or_else(|| {
        format!(
            "{}/{} is not verified for video. Ask the user to tag another video model in /scoped-models.",
            model.provider, model.id
        )
    })?;
    Ok((model, entry))
}

/// The provider's estimate as text, or `None` when it could not be had: the call goes on.
fn estimate(
    options: &VideoToolOptions,
    model: Model,
    request: VideoRequest,
    image_to_video: bool,
) -> Option<String> {
    let answer = options.backend.estimate(model, request, image_to_video);
    crate::manager::run_blocking(
        async move { tokio::time::timeout(ESTIMATE_TIMEOUT, answer).await },
    )?
    .ok()?
    .ok()?
    .map(|cost| cost.to_string())
}

/// The SHA-256 of a source picture, as hex. The run refuses a file that no longer has it.
pub(super) fn content_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `img-N` in the session folder, else a path (relative to `cwd`): a PNG, JPEG or WebP file.
/// Gives the file's real path, so a link cannot make the card name one file and upload
/// another, and the hash of what it holds now.
fn resolve_source(shown: &str, images: &Path, cwd: &Path) -> Result<(PathBuf, String), String> {
    let path = id_number(shown)
        .and_then(|n| find_image_file(images, n))
        .unwrap_or_else(|| resolve_read_path(shown, cwd));
    match check_source_file(&path, shown, MAX_SOURCE_BYTES) {
        Ok("image/gif") => Err(format!(
            "source_image \"{shown}\" is a GIF. Video takes a PNG, JPEG or WebP image."
        )),
        Ok(_) => std::fs::canonicalize(&path)
            .and_then(|real| {
                let bytes = std::fs::read(&real)?;
                Ok((real, content_hash(&bytes)))
            })
            .map_err(|e| format!("source_image \"{shown}\" cannot be read: {e}.")),
        Err(message) if id_number(shown).is_some() => {
            let newest = newest_ids(images, 5);
            Err(if newest.is_empty() {
                format!("{message} There are no images in this session yet.")
            } else {
                format!("{message} Images in this session: {}.", newest.join(", "))
            })
        }
        Err(message) => Err(message),
    }
}

/// The checks of `action: "resume"`, which only reads the job record.
fn resume(
    object: &Map<String, Value>,
    videos: &Path,
    options: &VideoToolOptions,
    mut problems: Vec<String>,
) -> Result<Value, String> {
    let extra: Vec<&str> = ["prompt", "seconds", "aspect_ratio", "source_image"]
        .into_iter()
        .filter(|key| object.contains_key(*key))
        .collect();
    if !extra.is_empty() {
        problems.push(format!(
            "resume takes only video. Leave out {}.",
            extra.join(", ")
        ));
    }
    let shown = text_of(object, "video");
    let found = record::id_number(shown).and_then(|n| {
        let found = Record::read(videos, n)?;
        Some((n, found))
    });
    let Some((n, job)) = found else {
        let open = record::resumable(videos);
        let known = if open.is_empty() {
            "There is no unfinished video in this session.".to_string()
        } else {
            format!("Unfinished videos: {}.", open.join(", "))
        };
        problems.push(format!(
            "resume needs video: the id of a job, like vid-1. {known}"
        ));
        return Err(problems.join("\n"));
    };
    let id = record::format_id(n);
    match job.state {
        State::Creating => problems.push(format!(
            "{id} has no job id: the create call never got an answer, so it cannot be resumed. It may have been charged: tell the user to check their Magic Hour library, and create again only if they ask."
        )),
        State::Failed => problems.push(format!(
            "{id} failed, so there is nothing to fetch."
        )),
        State::Saved => problems.push(match &job.file {
            Some(file) if Path::new(file).exists() => {
                format!("{id} is already saved to {file}.")
            }
            _ => format!("{id} was saved and its file is gone. The provider's copy lasts 24 hours."),
        }),
        State::Created => {}
    }
    if let Err(message) = (options.find_model)(&job.provider, &job.model) {
        problems.push(message);
    }
    if run::is_running(videos, n) {
        problems.push(format!("{id} is already being waited for."));
    } else if run::running_in(videos) >= MAX_RUNNING {
        problems.push(busy());
    }
    if !problems.is_empty() {
        return Err(problems.join("\n"));
    }
    Ok(json!({
        "action": "resume",
        "video": id,
        "model": format!("{}/{}", job.provider, job.model),
    }))
}
