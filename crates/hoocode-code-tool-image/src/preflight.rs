//! Preflight: every check on a call, before the user is asked. All problems are collected and
//! returned together, each with its fix. The result is the canonical arguments the gate shows,
//! the placeholder sees and the run uses.

use std::path::{Path, PathBuf};

use hoocode_ai_models::{image_model, ImageModel};
use hoocode_code_media::image_file_dimensions;
use hoocode_code_tool_api::{resolve_read_path, ToolContext};
use serde_json::{json, Map, Value};

use crate::files::{check_source_file, id_number, newest_ids, MAX_SOURCE_BYTES};
use crate::manager::running_in;
use crate::schema::{
    ratio_list, unknown_keys, Action, AspectRatio, Resolution, BAD_ACTION, BAD_ASPECT_RATIO,
    BAD_SIZE,
};
use crate::{ImageLimit, ImageToolOptions, MAX_RUNNING};

/// The longest prompt the image model is sent.
pub const PROMPT_MAX_CHARS: usize = 8000;

/// The fix for each parameter the model may have meant instead.
fn unknown_fix(key: &str) -> String {
    match key.to_ascii_lowercase().as_str() {
        "size" | "resolution" => "Use size: 1K, 2K or 4K.".into(),
        "width" | "height" | "dimensions" => {
            "Use aspect_ratio for the shape and size for the resolution.".into()
        }
        "path" | "image" | "images" | "source" | "input_image" => "Use source_image.".into(),
        "output" | "filename" | "output_path" => {
            "The file name is chosen for you; copy the file afterwards.".into()
        }
        "n" | "count" => "One image per call.".into(),
        "model" => "The user picks the model.".into(),
        "quality" | "style" => "Put it in the prompt.".into(),
        _ => format!("Valid parameters: {}.", crate::schema::PARAMS.join(", ")),
    }
}

/// The text of a call's arguments as the model sent them, checked. `Ok` is the canonical
/// arguments: `action`, `prompt`, `source_image` (absolute, edit only), `aspect_ratio` (when
/// given, or taken from the source: then `aspect_ratio_from` is `source`), `size` (when given)
/// and `model` (`provider/id`).
pub fn preflight(
    args: Value,
    ctx: Option<&ToolContext>,
    options: &ImageToolOptions,
) -> Result<Value, String> {
    let empty = Map::new();
    let object = args.as_object().unwrap_or(&empty);
    let dir = crate::files::images_dir(ctx.and_then(|c| c.session_file.as_deref()));
    let cwd = ctx
        .and_then(|c| c.cwd.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut problems: Vec<String> = Vec::new();

    for key in unknown_keys(object) {
        problems.push(format!(
            "Unknown parameter \"{key}\". {}",
            unknown_fix(&key)
        ));
    }

    // `prepare_arguments` sets the private key when the action was refused; the stand-in in
    // `action` is never a choice the model made, so the call is refused.
    let parsed_action = if object.contains_key(BAD_ACTION) {
        None
    } else {
        Action::parse(&text_of(object, "action"))
    };
    if parsed_action.is_none() {
        problems.push("action must be \"create\" or \"edit\".".into());
    }

    let prompt = text_of(object, "prompt");
    let prompt = prompt.trim().to_owned();
    if prompt.is_empty() {
        problems.push("prompt is empty. Describe the image.".into());
    } else if prompt.chars().count() > PROMPT_MAX_CHARS {
        problems.push(format!(
            "prompt is {} characters. The limit is {PROMPT_MAX_CHARS}. Shorten it and send again.",
            prompt.chars().count()
        ));
    }

    let ratio_raw = match object.get(BAD_ASPECT_RATIO).and_then(Value::as_str) {
        Some(refused) => refused.to_owned(),
        None => text_of(object, "aspect_ratio"),
    };
    let ratio = if ratio_raw.trim().is_empty() {
        None
    } else {
        match AspectRatio::parse(&ratio_raw) {
            Some(ratio) => Some(ratio),
            None => {
                problems.push(format!(
                    "aspect_ratio \"{}\" is not valid. Use {}.",
                    ratio_raw.trim(),
                    ratio_list()
                ));
                None
            }
        }
    };

    let size = match object.get(BAD_SIZE).and_then(Value::as_str) {
        Some(refused) => {
            problems.push(format!(
                "size \"{}\" is not valid. Use 1K, 2K or 4K. The shape is aspect_ratio.",
                refused.trim()
            ));
            None
        }
        None => Resolution::parse(&text_of(object, "size")),
    };

    let source_raw = text_of(object, "source_image");
    let has_source = !source_raw.trim().is_empty();
    let mut source: Option<PathBuf> = None;
    match parsed_action {
        Some(Action::Create) if has_source => problems.push(
            "create does not take source_image. To change an image, use action: \"edit\".".into(),
        ),
        Some(Action::Edit) if !has_source => {
            let mut message =
                "edit needs source_image. Example: source_image: \"img-1\".".to_owned();
            let newest = newest_ids(&dir, 5);
            if !newest.is_empty() {
                message.push_str(&format!(" Images in this session: {}.", newest.join(", ")));
            }
            problems.push(message);
        }
        Some(Action::Edit) => match resolve_source(source_raw.trim(), &dir, &cwd) {
            Ok(path) => source = Some(path),
            Err(message) => problems.push(message),
        },
        // Without a valid action, a source is still resolved so its own problem is reported.
        None if has_source => match resolve_source(source_raw.trim(), &dir, &cwd) {
            Ok(_) => {}
            Err(message) => problems.push(message),
        },
        _ => {}
    }

    let picked: Option<(String, &'static ImageModel)> = match (options.resolve_model)() {
        Err(message) => {
            problems.push(message);
            None
        }
        Ok(model) => match image_model(&model.provider, &model.id) {
            None => {
                problems.push(format!(
                    "{}/{} is not verified for images. Ask the user to tag another image model in /scoped-models.",
                    model.provider, model.id
                ));
                None
            }
            Some(entry) => {
                let key = format!("{}/{}", model.provider, model.id);
                if parsed_action == Some(Action::Edit) && !entry.edit {
                    problems.push(format!(
                        "{key} is not verified for editing. Ask the user to tag another image model in /scoped-models."
                    ));
                }
                if let Some(size) = size.map(Resolution::label) {
                    if !entry.resolutions.iter().any(|r| r == size) {
                        problems.push(format!(
                            "{key} does not make {size} images. It takes size {}. Leave size out, or ask the user to tag another image model in /scoped-models.",
                            entry.resolutions.join(", ")
                        ));
                    }
                }
                if let Some(limit) = options.health.limit(&limit_key(&key, size)) {
                    problems.push(limit_text(&key, size, &limit));
                }
                Some((key, entry))
            }
        },
    };

    if running_in(&dir) >= MAX_RUNNING {
        problems.push(format!(
            "{MAX_RUNNING} images are already being made. Wait for a result message, then try again."
        ));
    }

    if !problems.is_empty() {
        return Err(problems.join("\n"));
    }

    let mut canonical = Map::new();
    canonical.insert(
        "action".into(),
        json!(parsed_action.map(Action::as_str).unwrap_or("")),
    );
    canonical.insert("prompt".into(), json!(prompt));
    // An edit with no ratio keeps the source's shape: the endpoint takes the ratio as a field and
    // falls back to a square without one. A model that only reads words (`sizes: false`) is not
    // told: it sees the source, and "3:2" in words would reshape a 4:3 picture it might keep.
    let source_ratio = match (&source, &picked) {
        (Some(path), Some((_, entry))) if ratio.is_none() && entry.sizes => {
            image_file_dimensions(path).map(|(w, h)| AspectRatio::closest(w, h))
        }
        _ => None,
    };
    if let Some(path) = source {
        canonical.insert("source_image".into(), json!(path.to_string_lossy()));
    }
    if let Some(ratio) = ratio.or(source_ratio) {
        canonical.insert("aspect_ratio".into(), json!(ratio.label()));
    }
    if source_ratio.is_some() {
        canonical.insert("aspect_ratio_from".into(), json!("source"));
    }
    if let Some(size) = size {
        canonical.insert("size".into(), json!(size.label()));
    }
    let model_key = picked.map(|(key, _)| key).unwrap_or_default();
    canonical.insert("model".into(), json!(model_key));
    Ok(Value::Object(canonical))
}

/// What an image limit is recorded for: the model and the size (`agnes/agnes-image-2.5-flash:4K`).
/// A provider can refuse 4K and still make 2K, and limit one of its models alone.
pub fn limit_key(model: &str, size: Option<Resolution>) -> String {
    format!("{model}:{}", size.unwrap_or(Resolution::One).label())
}

/// The refusal while an image limit is in force. Nothing was asked or sent.
fn limit_text(model: &str, size: Option<Resolution>, limit: &ImageLimit) -> String {
    let said = if limit.message.is_empty() {
        String::new()
    } else {
        format!(" Provider message: \"{}\".", limit.message)
    };
    format!(
        "{model} just refused a {} image: quota or rate limit reached.{said} Nothing was sent. Tell the user. Do not try this size again for {} s; another size may work, if the user wants it.",
        size.unwrap_or(Resolution::One).label(),
        limit.retry_in.as_secs().max(1)
    )
}

/// The string at `key`; a missing or non-string value is empty.
fn text_of(object: &Map<String, Value>, key: &str) -> String {
    match object.get(key) {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// `img-N` in the session folder, else a path (relative to `cwd`). The file must pass
/// [`check_source_file`]. An id that is not there names the images that are.
fn resolve_source(shown: &str, dir: &Path, cwd: &Path) -> Result<PathBuf, String> {
    if let Some(n) = id_number(shown) {
        if let Some(path) = crate::files::find_image_file(dir, n) {
            check_source_file(&path, shown, MAX_SOURCE_BYTES)?;
            return Ok(path);
        }
    }
    let path = resolve_read_path(shown, cwd);
    match check_source_file(&path, shown, MAX_SOURCE_BYTES) {
        Ok(_) => Ok(path),
        Err(message) if id_number(shown).is_some() => {
            let newest = newest_ids(dir, 5);
            if newest.is_empty() {
                Err(format!(
                    "{message} There are no images in this session yet."
                ))
            } else {
                Err(format!(
                    "{message} Images in this session: {}.",
                    newest.join(", ")
                ))
            }
        }
        Err(message) => Err(message),
    }
}

/// The canonical arguments, read back: what the placeholder and the run use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canonical {
    pub action: Action,
    pub prompt: String,
    pub source: Option<PathBuf>,
    pub ratio: Option<AspectRatio>,
    /// `ratio` is the shape closest to the source, not one the call asked for.
    pub ratio_from_source: bool,
    pub size: Option<Resolution>,
    /// `provider/id` of the verified model.
    pub model: String,
}

impl Canonical {
    /// Reads the canonical arguments (as [`preflight`] returns them).
    pub fn from_args(args: &Value) -> Result<Self, String> {
        let object = args
            .as_object()
            .ok_or("the call has no checked arguments")?;
        let action =
            Action::parse(&text_of(object, "action")).ok_or("the call has no valid action")?;
        let model = text_of(object, "model");
        if model.is_empty() {
            return Err("the call has no model".into());
        }
        let source = match object.get("source_image").and_then(Value::as_str) {
            Some(path) if !path.is_empty() => Some(PathBuf::from(path)),
            _ => None,
        };
        let ratio = object
            .get("aspect_ratio")
            .and_then(Value::as_str)
            .and_then(AspectRatio::parse);
        let ratio_from_source = text_of(object, "aspect_ratio_from") == "source";
        Ok(Self {
            action,
            prompt: text_of(object, "prompt"),
            source,
            ratio,
            ratio_from_source,
            size: Resolution::parse(&text_of(object, "size")),
            model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_round_trips_through_its_json() {
        let args = json!({
            "action": "create",
            "prompt": "a fox",
            "aspect_ratio": "9:16",
            "size": "1K",
            "model": "opencode-go/gpt-6-luna",
        });
        let canonical = Canonical::from_args(&args).expect("canonical");
        assert_eq!(canonical.action, Action::Create);
        assert_eq!(canonical.prompt, "a fox");
        assert_eq!(canonical.ratio, Some(AspectRatio::Tall916));
        assert!(!canonical.ratio_from_source);
        assert_eq!(canonical.size, Some(Resolution::One));
        assert_eq!(canonical.source, None);
        assert_eq!(canonical.model, "opencode-go/gpt-6-luna");
    }

    #[test]
    fn unknown_fixes_name_the_right_parameter() {
        assert_eq!(unknown_fix("Size"), "Use size: 1K, 2K or 4K.");
        assert_eq!(unknown_fix("images"), "Use source_image.");
        assert_eq!(unknown_fix("count"), "One image per call.");
        assert!(unknown_fix("colour").starts_with("Valid parameters: action, prompt"));
    }
}
