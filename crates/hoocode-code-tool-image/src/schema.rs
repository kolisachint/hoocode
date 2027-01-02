//! The `Image` schema, the argument preparation that runs before validation, and the
//! value sets (`action`, `aspect_ratio`, `size`).
//!
//! The schema lists the values of `action`, `aspect_ratio` and `size` as an `enum`, so the model
//! sees them. A value that is not one of them is not left for validation to reject (its text would
//! not say what to do): [`prepare_arguments`] moves it to a private key, and preflight refuses
//! the call with the friendly text. Unknown keys are not rejected by the schema either
//! (no `additionalProperties: false`), so preflight can name them.

use serde_json::{json, Map, Value};

/// The parameters the tool knows. Any other key is refused by preflight.
pub const PARAMS: [&str; 5] = ["action", "prompt", "source_image", "aspect_ratio", "size"];

/// The prefix of the private keys. A model never sends them: [`prepare_arguments`] drops any
/// such key it is sent, and preflight never lists them as unknown parameters.
pub const PRIVATE_PREFIX: &str = "__";

/// Carries an `action` that is not `create` or `edit`. The required `action` then holds the
/// stand-in `create` so validation passes; preflight refuses the call whenever this key is set.
pub const BAD_ACTION: &str = "__bad_action";

/// Carries an `aspect_ratio` that is not one of the five. The real key is removed.
pub const BAD_ASPECT_RATIO: &str = "__bad_aspect_ratio";

/// Carries a `size` that is not one of the three. The real key is removed.
pub const BAD_SIZE: &str = "__bad_size";

/// The tool's `description`.
pub const DESCRIPTION: &str = "Create a new image, or edit an existing one. Always saves a new file; the source is never changed. Runs in the background: you get a message with the file path when it is done, so do not wait or poll. One image per request unless the user asks for more. When it is done, look at it once with Read before you report it. Keep the user's subject and intent; do not add details that change them. The provider may refuse real, named people: tell the user before you call.";

/// `prompt_snippet`: one line for the system prompt's tool list.
pub const PROMPT_SNIPPET: &str = "Create or edit an image in the background; it is saved to a file";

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

    /// Width divided by height.
    pub fn value(self) -> f64 {
        let (width, height) = self.dims();
        width / height
    }

    /// The shape closest to a picture of `width` x `height`. Compared on a log scale, so a tall
    /// picture gets the mirror of what its wide twin gets.
    pub fn closest(width: u32, height: u32) -> Self {
        let wanted = (f64::from(width.max(1)) / f64::from(height.max(1))).ln();
        let distance = |ratio: &AspectRatio| (ratio.value().ln() - wanted).abs();
        AspectRatio::ALL
            .into_iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .unwrap_or(AspectRatio::Square)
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

/// The three resolutions the tool takes. A model takes those its catalog row lists
/// (`ImageModel::resolutions`); without one the provider makes 1K.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    One,
    Two,
    Four,
}

impl Resolution {
    pub const ALL: [Resolution; 3] = [Resolution::One, Resolution::Two, Resolution::Four];

    /// As the catalog and the providers write it.
    pub fn label(self) -> &'static str {
        match self {
            Resolution::One => "1K",
            Resolution::Two => "2K",
            Resolution::Four => "4K",
        }
    }

    /// `2K`, `2k` and `2 K` are 2K. Nothing looser.
    pub fn parse(raw: &str) -> Option<Self> {
        let number = raw.trim().strip_suffix(['k', 'K'])?.trim_end();
        Resolution::ALL
            .into_iter()
            .find(|size| size.label().strip_suffix('K') == Some(number))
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
                "description": "create: one rich description (subject, setting, style, lighting, composition). edit: name the change and what to keep. Quote exact wording to draw. State counts, and what should be there, not what to avoid. The image model sees only this text, not the chat, so never write \"same as before\"."
            },
            "source_image": {
                "type": "string",
                "description": "Image to edit: a file path, or an id like img-1. Required for edit. Leave out for create."
            },
            "aspect_ratio": {
                "type": "string",
                "enum": ["1:1", "3:2", "2:3", "16:9", "9:16"],
                "description": "Shape of the image. Leave out unless the user cares: 9:16 phone, 16:9 wide screen, 1:1 icon. An edit without it keeps the source's shape where it can."
            },
            "size": {
                "type": "string",
                "enum": ["1K", "2K", "4K"],
                "description": "Resolution. Leave it out, for a web page too: it is then 1K, the one size every model makes. Set 2K or 4K only when the user's own words ask for it: a size, a print, a wallpaper. Not every model has them."
            }
        }
    })
}

/// `prepare_arguments`: runs before schema validation, so the schema's enums see only good
/// values and the friendly text of preflight wins.
///
/// - Private keys the model sent are dropped; only this function sets them.
/// - `action`, `aspect_ratio` and `size` accept the spellings [`Action::parse`],
///   [`AspectRatio::parse`] and [`Resolution::parse`] take, and are written in their canonical
///   form.
/// - A value that is not accepted moves to [`BAD_ACTION`], [`BAD_ASPECT_RATIO`] or [`BAD_SIZE`].
///   The real `aspect_ratio` or `size` key is removed; `action` gets the stand-in `create` (it is required).
///   Preflight reads the private key and always refuses the call.
/// - A missing or null `action` or `prompt` is `""` (preflight reports it); a null optional is
///   dropped; any other value becomes its JSON text.
///
/// Unknown keys are kept as sent: preflight refuses them.
pub fn prepare_arguments(args: Value) -> Value {
    let mut map = match args {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    map.retain(|key, _| !key.starts_with(PRIVATE_PREFIX));

    let action = text_of_value(map.remove("action"));
    match Action::parse(&action) {
        Some(parsed) => {
            map.insert("action".into(), json!(parsed.as_str()));
        }
        None => {
            map.insert("action".into(), json!("create"));
            map.insert(BAD_ACTION.into(), json!(action));
        }
    }

    let prompt = text_of_value(map.remove("prompt"));
    map.insert("prompt".into(), json!(prompt));

    match map.remove("source_image") {
        None | Some(Value::Null) => {}
        Some(value) => {
            map.insert("source_image".into(), json!(text_of_value(Some(value))));
        }
    }

    prepare_choice(&mut map, "aspect_ratio", BAD_ASPECT_RATIO, |raw| {
        AspectRatio::parse(raw).map(AspectRatio::label)
    });
    prepare_choice(&mut map, "size", BAD_SIZE, |raw| {
        Resolution::parse(raw).map(Resolution::label)
    });
    Value::Object(map)
}

/// Writes the optional `key` in the canonical form `parse` gives. An empty value is dropped; one
/// `parse` refuses moves to `bad_key`.
fn prepare_choice(
    map: &mut Map<String, Value>,
    key: &str,
    bad_key: &str,
    parse: impl Fn(&str) -> Option<&'static str>,
) {
    let raw = text_of_value(map.remove(key));
    if raw.trim().is_empty() {
        return;
    }
    match parse(&raw) {
        Some(label) => map.insert(key.into(), json!(label)),
        None => map.insert(bad_key.into(), json!(raw)),
    };
}

/// An argument's text: a string as it is, a missing or null one as `""`, anything else as its
/// JSON text.
fn text_of_value(value: Option<Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text,
        Some(other) => other.to_string(),
    }
}

/// The keys a call carried, for the unknown-parameter check. Private keys are not listed.
pub fn unknown_keys(args: &Map<String, Value>) -> Vec<String> {
    unknown_keys_of(args, &PARAMS)
}

/// [`unknown_keys`] against another tool's parameters.
pub fn unknown_keys_of(args: &Map<String, Value>, params: &[&str]) -> Vec<String> {
    args.keys()
        .filter(|key| !key.starts_with(PRIVATE_PREFIX) && !params.contains(&key.as_str()))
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
    fn the_closest_ratio_treats_tall_and_wide_alike() {
        for (width, height, wide, tall) in [
            (1312, 736, AspectRatio::Wide169, AspectRatio::Tall916),
            (1200, 800, AspectRatio::Wide32, AspectRatio::Tall23),
            (4000, 3000, AspectRatio::Wide32, AspectRatio::Tall23),
            (1024, 1024, AspectRatio::Square, AspectRatio::Square),
            (1100, 1000, AspectRatio::Square, AspectRatio::Square),
            (3000, 1000, AspectRatio::Wide169, AspectRatio::Tall916),
            (50_000, 1, AspectRatio::Wide169, AspectRatio::Tall916),
        ] {
            assert_eq!(AspectRatio::closest(width, height), wide);
            assert_eq!(AspectRatio::closest(height, width), tall);
        }
        assert_eq!(AspectRatio::closest(0, 0), AspectRatio::Square);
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
    fn prepare_writes_accepted_spellings_in_canonical_form() {
        let prepared = prepare_arguments(json!({
            "action": " Create ",
            "prompt": "a fox",
            "aspect_ratio": "16x9",
        }));
        assert_eq!(prepared["action"], json!("create"));
        assert_eq!(prepared["aspect_ratio"], json!("16:9"));
        assert!(prepared.get(BAD_ACTION).is_none());
        assert!(prepared.get(BAD_ASPECT_RATIO).is_none());
    }

    #[test]
    fn prepare_moves_a_refused_action_to_its_private_key_with_a_stand_in() {
        let prepared = prepare_arguments(json!({"action": "make", "prompt": "a fox"}));
        assert_eq!(prepared["action"], json!("create"));
        assert_eq!(prepared[BAD_ACTION], json!("make"));
        let missing = prepare_arguments(json!({"prompt": "a fox"}));
        assert_eq!(missing["action"], json!("create"));
        assert_eq!(missing[BAD_ACTION], json!(""));
        let number = prepare_arguments(json!({"action": 3, "prompt": "a fox"}));
        assert_eq!(number[BAD_ACTION], json!("3"));
    }

    #[test]
    fn prepare_moves_a_refused_ratio_and_removes_the_real_key() {
        let prepared = prepare_arguments(json!({"action": "create", "aspect_ratio": "vertical"}));
        assert!(prepared.get("aspect_ratio").is_none());
        assert_eq!(prepared[BAD_ASPECT_RATIO], json!("vertical"));
        let numeric = prepare_arguments(json!({"action": "create", "aspect_ratio": 16}));
        assert_eq!(numeric[BAD_ASPECT_RATIO], json!("16"));
        let empty = prepare_arguments(json!({"action": "create", "aspect_ratio": "  "}));
        assert!(empty.get("aspect_ratio").is_none());
        assert!(empty.get(BAD_ASPECT_RATIO).is_none());
    }

    #[test]
    fn prepare_fills_prompt_and_drops_null_optionals_and_keeps_unknown_keys() {
        let prepared = prepare_arguments(json!({
            "action": "create",
            "source_image": null,
            "size": null,
            "colour": "red",
        }));
        assert_eq!(prepared["prompt"], json!(""));
        assert!(prepared.get("source_image").is_none());
        assert!(prepared.get("size").is_none());
        assert_eq!(
            prepared["colour"],
            json!("red"),
            "unknown keys stay as sent"
        );
    }

    #[test]
    fn size_accepts_its_spellings_and_moves_the_rest() {
        assert_eq!(Resolution::parse("2k"), Some(Resolution::Two));
        assert_eq!(Resolution::parse(" 4 K "), Some(Resolution::Four));
        assert_eq!(Resolution::parse("1K"), Some(Resolution::One));
        for refused in ["", "K", "2", "8K", "2048", "1024x1024", "2KK", "big"] {
            assert_eq!(Resolution::parse(refused), None, "{refused}");
        }
        let prepared = prepare_arguments(json!({"action": "create", "size": "2k"}));
        assert_eq!(prepared["size"], json!("2K"));
        assert!(prepared.get(BAD_SIZE).is_none());
        let refused = prepare_arguments(json!({"action": "create", "size": 2048}));
        assert!(refused.get("size").is_none());
        assert_eq!(refused[BAD_SIZE], json!("2048"));
        let empty = prepare_arguments(json!({"action": "create", "size": " "}));
        assert!(empty.get("size").is_none());
        assert!(empty.get(BAD_SIZE).is_none());
    }

    #[test]
    fn prepare_drops_private_keys_the_model_sent() {
        let prepared = prepare_arguments(json!({
            "action": "create",
            "prompt": "a fox",
            "__bad_action": "forged",
            "__other": 1,
        }));
        assert!(prepared.get(BAD_ACTION).is_none());
        assert!(prepared.get("__other").is_none());
        assert_eq!(prepared["action"], json!("create"));
    }

    #[test]
    fn a_non_object_becomes_a_call_with_both_problems_flagged() {
        let prepared = prepare_arguments(json!("x"));
        assert_eq!(
            prepared,
            json!({"action": "create", "prompt": "", (BAD_ACTION): ""})
        );
    }
}
