//! The `Image` schema, the argument preparation that runs before validation, and the
//! two value sets (`action`, `aspect_ratio`).
//!
//! The schema lists the values of `action` and `aspect_ratio` as an `enum`, so the model sees
//! them. A value that is not one of them is not left for validation to reject (its text would
//! not say what to do): [`prepare_arguments`] moves it to a private key, and preflight refuses
//! the call with the friendly text. Unknown keys are not rejected by the schema either
//! (no `additionalProperties: false`), so preflight can name them.

use serde_json::{json, Map, Value};

/// The parameters the tool knows. Any other key is refused by preflight.
pub const PARAMS: [&str; 4] = ["action", "prompt", "source_image", "aspect_ratio"];

/// The prefix of the private keys. A model never sends them: [`prepare_arguments`] drops any
/// such key it is sent, and preflight never lists them as unknown parameters.
pub const PRIVATE_PREFIX: &str = "__";

/// Carries an `action` that is not `create` or `edit`. The required `action` then holds the
/// stand-in `create` so validation passes; preflight refuses the call whenever this key is set.
pub const BAD_ACTION: &str = "__bad_action";

/// Carries an `aspect_ratio` that is not one of the five. The real key is removed.
pub const BAD_ASPECT_RATIO: &str = "__bad_aspect_ratio";

/// The tool's `description`.
pub const DESCRIPTION: &str = "Create a new image, or edit an existing one. Always saves a new file; the source is never changed. Runs in the background: you get a message with the file path when it is done, so do not wait or poll. One image per request unless the user asks for more. To look at an image, use Read.";

/// `prompt_snippet`: one line for the system prompt's tool list.
pub const PROMPT_SNIPPET: &str = "Create or edit an image in the background; it is saved to a file";

/// `prompt_guidelines`: at most one line.
pub const PROMPT_GUIDELINE: &str = "Image: one call per image; use Read to look at the saved file.";

/// What `action` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Edit,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Create => "create",
            Action::Edit => "edit",
        }
    }

    /// `create` and `edit`; case and surrounding spaces do not count.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_lowercase().as_str() {
            "create" => Some(Action::Create),
            "edit" => Some(Action::Edit),
            _ => None,
        }
    }
}

/// The five shapes the tool takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectRatio {
    Square,
    Wide32,
    Tall23,
    Wide169,
    Tall916,
}

impl AspectRatio {
    pub const ALL: [AspectRatio; 5] = [
        AspectRatio::Square,
        AspectRatio::Wide32,
        AspectRatio::Tall23,
        AspectRatio::Wide169,
        AspectRatio::Tall916,
    ];

    /// The ratio as the user writes it: `1:1`, `3:2`, `2:3`, `16:9`, `9:16`.
    pub fn label(self) -> &'static str {
        match self {
            AspectRatio::Square => "1:1",
            AspectRatio::Wide32 => "3:2",
            AspectRatio::Tall23 => "2:3",
            AspectRatio::Wide169 => "16:9",
            AspectRatio::Tall916 => "9:16",
        }
    }

    /// The word the prompt uses for the shape.
    pub fn word(self) -> &'static str {
        match self {
            AspectRatio::Square => "square",
            AspectRatio::Wide32 => "wide 3:2",
            AspectRatio::Tall23 => "tall 2:3",
            AspectRatio::Wide169 => "wide",
            AspectRatio::Tall916 => "tall",
        }
    }

    /// The `size` the hosted tool takes for this shape, when the model follows sizes.
    pub fn size(self) -> &'static str {
        match self {
            AspectRatio::Square => "1024x1024",
            AspectRatio::Wide32 => "1536x1024",
            AspectRatio::Tall23 => "1024x1536",
            AspectRatio::Wide169 => "1824x1024",
            AspectRatio::Tall916 => "1024x1824",
        }
    }

    /// Width and height of the shape.
    pub fn dims(self) -> (f64, f64) {
        match self {
            AspectRatio::Square => (1.0, 1.0),
            AspectRatio::Wide32 => (3.0, 2.0),
            AspectRatio::Tall23 => (2.0, 3.0),
            AspectRatio::Wide169 => (16.0, 9.0),
            AspectRatio::Tall916 => (9.0, 16.0),
        }
    }

    /// `16:9`, `16x9`, `16/9` and `16 : 9` are 16:9. Nothing looser.
    pub fn parse(raw: &str) -> Option<Self> {
        let parts: Vec<&str> = raw.trim().split([':', 'x', '/']).collect();
        let [width, height] = parts.as_slice() else {
            return None;
        };
        let key = format!("{}:{}", width.trim(), height.trim());
        AspectRatio::ALL.into_iter().find(|r| r.label() == key)
    }
}

/// The accepted shapes, for messages: `1:1, 3:2, 2:3, 16:9 or 9:16`.
pub fn ratio_list() -> String {
    let labels: Vec<&str> = AspectRatio::ALL.iter().map(|r| r.label()).collect();
    let (last, rest) = labels.split_last().expect("five shapes");
    format!("{} or {last}", rest.join(", "))
}

/// The tool's JSON schema, as the model sees it.
pub fn parameters_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action", "prompt"],
        "properties": {
            "action": {
                "type": "string",
                "enum": ["create", "edit"],
                "description": "\"create\" = make a new image. \"edit\" = change source_image."
            },
            "prompt": {
                "type": "string",
                "description": "create: describe the whole image. edit: say what to change and what to keep. The image model sees only this text, not the chat, so never write \"same as before\"."
            },
            "source_image": {
                "type": "string",
                "description": "Image to edit: a file path, or an id like img-1. Required for edit. Leave out for create."
            },
            "aspect_ratio": {
                "type": "string",
                "enum": ["1:1", "3:2", "2:3", "16:9", "9:16"],
                "description": "Shape of the image. Leave out unless the user cares: 9:16 phone, 16:9 wide screen, 1:1 icon."
            }
        }
    })
}

/// `prepare_arguments`: runs before schema validation. It makes the four parameters strings
/// (a missing or null `action` or `prompt` becomes `""`, which preflight reports; a null
/// optional is dropped; any other value becomes its JSON text), so validation never stops a
/// call with its own message. Unknown keys are kept as sent: preflight refuses them.
pub fn prepare_arguments(args: Value) -> Value {
    let Value::Object(mut map) = args else {
        return json!({});
    };
    for key in ["action", "prompt"] {
        let text = match map.get(key) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        map.insert(key.to_owned(), Value::String(text));
    }
    for key in ["source_image", "aspect_ratio"] {
        let replacement = match map.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::String(_)) => continue,
            Some(other) => Some(other.to_string()),
        };
        match replacement {
            Some(text) => {
                map.insert(key.to_owned(), Value::String(text));
            }
            None => {
                map.remove(key);
            }
        }
    }
    Value::Object(map)
}

/// The keys a call carried, for the unknown-parameter check.
pub fn unknown_keys(args: &Map<String, Value>) -> Vec<String> {
    args.keys()
        .filter(|key| !PARAMS.contains(&key.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_accepts_the_three_spellings_and_nothing_looser() {
        assert_eq!(AspectRatio::parse("16:9"), Some(AspectRatio::Wide169));
        assert_eq!(AspectRatio::parse("16x9"), Some(AspectRatio::Wide169));
        assert_eq!(AspectRatio::parse("16/9"), Some(AspectRatio::Wide169));
        assert_eq!(AspectRatio::parse("16 : 9"), Some(AspectRatio::Wide169));
        assert_eq!(AspectRatio::parse(" 9:16 "), Some(AspectRatio::Tall916));
        assert_eq!(AspectRatio::parse("016:9"), None);
        assert_eq!(AspectRatio::parse("16 9"), None);
        assert_eq!(AspectRatio::parse("16:9:1"), None);
        assert_eq!(AspectRatio::parse("vertical"), None);
        assert_eq!(AspectRatio::parse(""), None);
    }

    #[test]
    fn ratio_list_names_all_five() {
        assert_eq!(ratio_list(), "1:1, 3:2, 2:3, 16:9 or 9:16");
    }

    #[test]
    fn action_ignores_case_and_spaces() {
        assert_eq!(Action::parse(" Create "), Some(Action::Create));
        assert_eq!(Action::parse("EDIT"), Some(Action::Edit));
        assert_eq!(Action::parse("make"), None);
    }

    #[test]
    fn prepare_fills_required_and_drops_null_optionals() {
        let prepared = prepare_arguments(json!({
            "action": null,
            "source_image": null,
            "aspect_ratio": 16,
            "size": "big",
        }));
        assert_eq!(prepared["action"], json!(""));
        assert_eq!(prepared["prompt"], json!(""));
        assert!(prepared.get("source_image").is_none());
        assert_eq!(prepared["aspect_ratio"], json!("16"));
        assert_eq!(prepared["size"], json!("big"), "unknown keys stay as sent");
    }

    #[test]
    fn prepare_turns_a_non_object_into_an_empty_call() {
        assert_eq!(prepare_arguments(json!("x")), json!({}));
    }
}
