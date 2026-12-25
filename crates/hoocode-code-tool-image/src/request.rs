//! The request to the image model: its context, its stream options, and the body hook that
//! asks for the hosted `image_generation` tool.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hoocode_ai_models::ImageModel;
use hoocode_ai_types::{
    AbortSignal, Content, Context, ImageContent, Message, Model, OnPayload, SimpleStreamOptions,
    TextContent, Transport, UserContent, UserMessage,
};
use serde_json::{json, Value};

use crate::schema::{AspectRatio, Resolution};

/// The system prompt: one tool call, no text.
pub const SYSTEM_PROMPT: &str = "You make images. Call the image_generation tool exactly once for the user's request. Do not reply with text.";

/// How long one image may take before it is given up (the provider's timeout too).
pub const RUN_TIMEOUT: Duration = Duration::from_secs(240);

/// What the body hook needs from the verified model and the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyShape {
    /// A chat model's hosted `image_generation` tool.
    Hosted {
        /// The tool's `size`. Only for a model that follows sizes, and only with a ratio.
        size: Option<&'static str>,
        /// `tool_choice` names the tool (else `auto`).
        force_tool: bool,
    },
    /// A REST image endpoint (an image-only model): the provider takes the ratio and the
    /// resolution itself.
    Rest {
        aspect_ratio: Option<&'static str>,
        /// `1K`, `2K` or `4K`; the provider's own default without one.
        resolution: Option<&'static str>,
    },
}

impl BodyShape {
    pub fn new(
        model: &ImageModel,
        image_only: bool,
        ratio: Option<AspectRatio>,
        resolution: Option<Resolution>,
    ) -> Self {
        if image_only {
            return Self::Rest {
                aspect_ratio: ratio.map(AspectRatio::label),
                resolution: resolution.map(Resolution::label),
            };
        }
        Self::Hosted {
            size: if model.sizes {
                ratio.map(AspectRatio::size)
            } else {
                None
            },
            force_tool: model.force_tool,
        }
    }
}

/// The user text: the prompt, then the shape in words when a ratio was asked for.
pub fn user_text(prompt: &str, ratio: Option<AspectRatio>) -> String {
    match ratio {
        Some(ratio) => format!(
            "{prompt}\n\nAspect ratio: {} ({}).",
            ratio.label(),
            ratio.word()
        ),
        None => prompt.to_owned(),
    }
}

/// The request's context: the system prompt and one user message. For an edit the source image
/// comes first, as `(mime, base64)`.
pub fn build_context(
    prompt: &str,
    ratio: Option<AspectRatio>,
    source: Option<(&str, &str)>,
) -> Context {
    let text = user_text(prompt, ratio);
    let content = match source {
        None => UserContent::Text(text),
        Some((mime, data)) => UserContent::Blocks(vec![
            Content::Image(ImageContent {
                data: data.to_owned(),
                media_type: mime.to_owned(),
            }),
            Content::Text(TextContent::new(text)),
        ]),
    };
    Context::new(
        SYSTEM_PROMPT.to_owned(),
        vec![Message::User(UserMessage {
            content,
            timestamp: hoocode_ai_types::now_ms(),
        })],
        Vec::new(),
    )
}

/// Rewrites a request body. For a REST endpoint it adds `aspect_ratio` and `size`. For the hosted
/// tool: `tools` is the one image tool (with its `size`
/// when the shape has one), `tool_choice` names it or is `auto`, and `parallel_tool_calls` goes.
/// The rest of the body is left as it is.
pub fn shape_body(mut body: Value, shape: &BodyShape) -> Value {
    let Some(object) = body.as_object_mut() else {
        return body;
    };
    let (size, force_tool) = match *shape {
        BodyShape::Hosted { size, force_tool } => (size, force_tool),
        BodyShape::Rest {
            aspect_ratio,
            resolution,
        } => {
            if let Some(ratio) = aspect_ratio {
                object.insert("aspect_ratio".into(), json!(ratio));
            }
            if let Some(resolution) = resolution {
                object.insert("size".into(), json!(resolution));
            }
            return body;
        }
    };
    let mut tool = json!({"type": "image_generation"});
    if let Some(size) = size {
        tool["size"] = json!(size);
    }
    object.insert("tools".into(), json!([tool]));
    let choice = if force_tool {
        json!({"type": "image_generation"})
    } else {
        json!("auto")
    };
    object.insert("tool_choice".into(), choice);
    object.remove("parallel_tool_calls");
    body
}

/// The stream options of one image run: no retries, SSE, the run timeout, a fresh session id
/// (not the chat's), the child abort signal, and the body hook.
pub fn request_options(
    session_id: String,
    signal: AbortSignal,
    shape: BodyShape,
) -> SimpleStreamOptions {
    let hook: OnPayload<Model> =
        OnPayload::sync(move |payload, _model| Some(shape_body(payload.clone(), &shape)));
    SimpleStreamOptions {
        max_retries: Some(0),
        transport: Some(Transport::Sse),
        timeout_ms: Some(RUN_TIMEOUT.as_millis() as u64),
        signal: Some(signal),
        session_id: Some(session_id),
        on_payload: Some(hook),
        ..Default::default()
    }
}

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A token that is unique in this process and across runs: time, process id and a counter.
pub fn unique_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{:x}-{counter:x}", std::process::id())
}

/// The session id of one image run: a fresh one, not the chat's.
pub fn new_session_id() -> String {
    format!("image-{}", unique_token())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_body() -> Value {
        json!({
            "model": "gpt-6-luna",
            "input": [],
            "parallel_tool_calls": true,
            "tools": [{"type": "web_search"}],
            "stream": true,
        })
    }

    #[test]
    fn sizes_and_forced_tool_follow_the_model_flags() {
        let shape = BodyShape::Hosted {
            size: Some("1024x1536"),
            force_tool: true,
        };
        let body = shape_body(sample_body(), &shape);
        assert_eq!(
            body["tools"],
            json!([{"type": "image_generation", "size": "1024x1536"}])
        );
        assert_eq!(body["tool_choice"], json!({"type": "image_generation"}));
        assert!(body.get("parallel_tool_calls").is_none());
        assert_eq!(body["input"], json!([]), "the rest of the body is kept");
        assert_eq!(body["stream"], json!(true));
    }

    #[test]
    fn a_model_without_sizes_or_forcing_gets_no_size_and_auto() {
        let shape = BodyShape::Hosted {
            size: None,
            force_tool: false,
        };
        let body = shape_body(sample_body(), &shape);
        assert_eq!(body["tools"], json!([{"type": "image_generation"}]));
        assert_eq!(body["tool_choice"], json!("auto"));
    }

    #[test]
    fn shape_comes_from_the_model_and_the_ratio() {
        let model = ImageModel {
            provider: "p".into(),
            id: "m".into(),
            edit: false,
            sizes: true,
            force_tool: true,
            format: "png".into(),
            max_source: None,
            resolutions: vec!["1K".into(), "2K".into()],
            verified: "2026-12-23".into(),
        };
        let hosted = |size| BodyShape::Hosted {
            size,
            force_tool: true,
        };
        let tall = Some(AspectRatio::Tall23);
        assert_eq!(
            BodyShape::new(&model, false, tall, None),
            hosted(Some("1024x1536"))
        );
        assert_eq!(BodyShape::new(&model, false, None, None), hosted(None));
        let no_sizes = ImageModel {
            sizes: false,
            ..model.clone()
        };
        assert_eq!(
            BodyShape::new(&no_sizes, false, tall, Some(Resolution::One)),
            hosted(None)
        );
        assert_eq!(
            BodyShape::new(&model, true, tall, Some(Resolution::Two)),
            BodyShape::Rest {
                aspect_ratio: Some("2:3"),
                resolution: Some("2K"),
            }
        );
    }

    #[test]
    fn a_rest_body_only_gains_the_ratio_and_the_size() {
        let shape = |resolution| BodyShape::Rest {
            aspect_ratio: Some("16:9"),
            resolution,
        };
        assert_eq!(
            shape_body(json!({"prompt": "a fox"}), &shape(None)),
            json!({"prompt": "a fox", "aspect_ratio": "16:9"})
        );
        assert_eq!(
            shape_body(json!({"prompt": "a fox"}), &shape(Some("4K"))),
            json!({"prompt": "a fox", "aspect_ratio": "16:9", "size": "4K"})
        );
    }

    #[test]
    fn user_text_names_the_shape_in_words() {
        assert_eq!(
            user_text("a fox", Some(AspectRatio::Tall916)),
            "a fox\n\nAspect ratio: 9:16 (tall)."
        );
        assert_eq!(user_text("a fox", None), "a fox");
    }

    #[test]
    fn session_ids_are_fresh() {
        assert_ne!(new_session_id(), new_session_id());
        assert!(new_session_id().starts_with("image-"));
    }
}
