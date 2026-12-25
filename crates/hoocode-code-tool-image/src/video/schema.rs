//! The `Video` schema and the argument preparation that runs before validation. As for
//! `Image`, a value the schema would reject moves to a private key, so preflight can refuse
//! it with a text that says what to do.

use serde_json::{json, Map, Value};

use crate::schema::{AspectRatio, PRIVATE_PREFIX};

/// The parameters the tool knows. Any other key is refused by preflight.
pub const PARAMS: [&str; 6] = [
    "action",
    "prompt",
    "seconds",
    "aspect_ratio",
    "source_image",
    "video",
];

/// Carries an `action` that is not `create` or `resume`.
pub const BAD_ACTION: &str = "__bad_action";

/// Carries a `seconds` that is not a whole number.
pub const BAD_SECONDS: &str = "__bad_seconds";

pub const DESCRIPTION: &str = "Create a short video from text, or animate a picture. Costs the user money, so make one per request and keep it short. Runs in the background: a message brings the file path, so do not wait or poll. You cannot watch the video; do not claim you checked it. If a run stopped after the video was charged, use action \"resume\" with its id; never create it again.";

pub const PROMPT_SNIPPET: &str =
    "Create a short video in the background (costs money); it is saved to a file";

/// The tool's JSON schema, as the model sees it.
pub fn parameters_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": {
                "type": "string",
                "enum": ["create", "resume"],
                "description": "\"create\" = make a new video. \"resume\" = fetch one that was already charged."
            },
            "prompt": {
                "type": "string",
                "description": "For create. One shot: subject, action, setting, camera movement, light and style. The video model sees only this text."
            },
            "seconds": {
                "type": "integer",
                "description": "For create. Length in seconds. Leave out for 5."
            },
            "aspect_ratio": {
                "type": "string",
                "description": "For create without source_image. Leave out for 16:9."
            },
            "source_image": {
                "type": "string",
                "description": "For create. A picture to animate: a file path, or an id like img-1. The file is uploaded to the video provider, and the video takes its shape."
            },
            "video": {
                "type": "string",
                "description": "For resume. The id, like vid-1."
            }
        }
    })
}

/// A string as it is; a missing or null value as `""`; anything else as its JSON text.
fn text(value: Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text,
        other => other.to_string(),
    }
}

/// `prepare_arguments`: writes accepted spellings in canonical form and moves refused values to
/// private keys. Private keys the model sent are dropped. Unknown keys stay, for preflight.
pub fn prepare_arguments(args: Value) -> Value {
    let mut map = match args {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    map.retain(|key, value| !key.starts_with(PRIVATE_PREFIX) && !value.is_null());

    let action = map.remove("action").map(text).unwrap_or_default();
    let parsed = action.trim().to_lowercase();
    if parsed == "create" || parsed == "resume" {
        map.insert("action".into(), json!(parsed));
    } else {
        // The required key needs a value to pass validation; preflight refuses the call.
        map.insert("action".into(), json!("create"));
        map.insert(BAD_ACTION.into(), json!(action));
    }

    for key in ["prompt", "source_image", "video"] {
        if let Some(value) = map.remove(key) {
            map.insert(key.into(), json!(text(value)));
        }
    }

    if let Some(value) = map.remove("seconds") {
        let raw = text(value);
        match raw.trim().trim_end_matches('s').trim().parse::<u32>() {
            Ok(seconds) => {
                map.insert("seconds".into(), json!(seconds));
            }
            Err(_) => {
                map.insert(BAD_SECONDS.into(), json!(raw));
            }
        }
    }

    if let Some(value) = map.remove("aspect_ratio") {
        let raw = text(value);
        if !raw.trim().is_empty() {
            // An unknown shape is kept as written; preflight checks it against the model.
            let shape = match AspectRatio::parse(&raw) {
                Some(ratio) => ratio.label().to_owned(),
                None => raw.trim().to_owned(),
            };
            map.insert("aspect_ratio".into(), json!(shape));
        }
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_writes_canonical_values_and_moves_refused_ones() {
        let prepared = prepare_arguments(json!({
            "action": " Create ", "prompt": "a fox", "seconds": "8s",
            "aspect_ratio": "9x16", "source_image": null, "__bad_action": "forged",
        }));
        assert_eq!(
            prepared,
            json!({"action": "create", "prompt": "a fox", "seconds": 8, "aspect_ratio": "9:16"})
        );
        let refused = prepare_arguments(json!({"action": "make", "seconds": 2.5}));
        assert_eq!(refused["action"], json!("create"));
        assert_eq!(refused[BAD_ACTION], json!("make"));
        assert_eq!(refused[BAD_SECONDS], json!("2.5"));
        assert!(refused.get("seconds").is_none());
    }
}
