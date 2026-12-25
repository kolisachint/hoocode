//! REST image endpoints: the image-only APIs (`hoocode_ai_types::IMAGE_ONLY_APIS`).
//!
//! One request, one image, no retries. The request body starts as
//! `{"model", "prompt", "image"?, "aspect_ratio"?}` (`image` is a data URL, the ratio
//! like `16:9`), goes through `onPayload`, and each backend turns it into its own wire
//! form. A field the backend does not know is sent as it is. The answer is one
//! [`Content::Image`].
//!
//! A new provider is a module here, a [`backend`] arm and an entry in
//! `IMAGE_ONLY_APIS`.

mod agnes;
mod cloudflare;
mod download;
#[cfg(test)]
mod tests;

use std::time::Duration;

use futures_util::StreamExt;
use hoocode_ai_stream::{
    create_assistant_message_event_stream, spawn_producer, AssistantMessageEventStream,
};
use hoocode_ai_types::{
    AbortSignal, AssistantMessage, AssistantMessageEvent, Content, Context, ImageContent, Message,
    Model, OnPayload, OnResponse, SimpleStreamOptions, StopReason, UserContent, ABORTED_MESSAGE,
};
use serde_json::{Map, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The request timeout when the caller sets none.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(240);

/// The most bytes of a reply read: a 20 MB image in base64, and room around it.
const REPLY_MAX: usize = 32 * 1024 * 1024;

/// The most characters of an error body kept in the message.
const ERROR_BODY_MAX: usize = 300;

#[derive(Debug, Clone, Copy)]
enum Backend {
    Cloudflare,
    Agnes,
}

fn backend(api: &str) -> Option<Backend> {
    match api {
        "cloudflare-workers-ai-images" => Some(Backend::Cloudflare),
        "agnes-images" => Some(Backend::Agnes),
        _ => None,
    }
}

/// What one backend call needs.
struct Call<'a> {
    client: reqwest::Client,
    model: &'a Model,
    api_key: &'a str,
    options: &'a SimpleStreamOptions,
}

impl Call<'_> {
    /// `request` with the key and the model's and caller's headers.
    fn authorized(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut request = request.bearer_auth(self.api_key);
        let headers = self.model.headers.iter().chain(&self.options.headers);
        for (name, value) in headers.flatten() {
            request = request.header(name, value);
        }
        request
    }

    /// Sends the request and returns the JSON reply; a refused one is an error that
    /// names the status and the provider's own message.
    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value, String> {
        let response = self
            .authorized(request)
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        OnResponse::notify(
            self.options.on_response.as_ref(),
            hoocode_ai_util::provider_response(&response),
            self.model,
        )
        .await;
        let body = read_capped(response, REPLY_MAX).await?;
        let body = String::from_utf8_lossy(&body);
        if !(200..300).contains(&status) {
            return Err(http_error(status, &body));
        }
        serde_json::from_str(&body).map_err(|e| format!("the reply was not JSON: {e}"))
    }
}

/// Without the URL: it can hold the account id, and this text reaches the transcript.
fn transport_error(error: reqwest::Error) -> String {
    let error = error.without_url();
    format!("connection to the image provider failed: {error}")
}

/// The body, read in chunks and refused past `max` bytes.
async fn read_capped(response: reqwest::Response, max: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(transport_error)?;
        if bytes.len() + chunk.len() > max {
            return Err("the image provider's reply is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// `HTTP <status>: <code> <message>`, from the Cloudflare (`errors[0]`) or the
/// OpenAI (`error`) error shape, else the start of the body.
fn http_error(status: u16, body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let error = [&json["errors"][0], &json["error"], &json]
        .into_iter()
        .find(|e| e["message"].is_string());
    let detail = match error {
        Some(error) => {
            let code = match &error["code"] {
                Value::Number(n) => format!("{n} "),
                Value::String(s) if !s.is_empty() => format!("{s} "),
                _ => String::new(),
            };
            format!("{code}{}", error["message"].as_str().unwrap_or_default())
        }
        None => body.chars().take(ERROR_BODY_MAX).collect(),
    };
    format!("HTTP {status}: {detail}")
}

/// `streamSimple` of the image-only APIs. A missing or unusable key is an immediate
/// `Err`; every later failure ends the stream with an `error` event.
pub fn stream(
    model: Model,
    context: Context,
    options: SimpleStreamOptions,
) -> Result<AssistantMessageEventStream, BoxError> {
    let backend = backend(&model.api).ok_or_else(|| format!("Not an image API: {}", model.api))?;
    let api_key = options
        .api_key
        .clone()
        .filter(|k| !k.is_empty())
        .or_else(|| hoocode_ai_env::get_env_api_key(&model.provider))
        .ok_or_else(|| format!("No API key for provider: {}", model.provider))?;
    if let Some(problem) = hoocode_ai_env::api_key_problem(&model.provider, &api_key) {
        return Err(problem.into());
    }
    let stream = create_assistant_message_event_stream();
    let sender = stream.clone();
    spawn_producer(&stream, async move {
        run(backend, model, context, options, api_key, sender).await;
    });
    Ok(stream)
}

async fn run(
    backend: Backend,
    model: Model,
    context: Context,
    options: SimpleStreamOptions,
    api_key: String,
    sender: AssistantMessageEventStream,
) {
    let signal = options.signal.clone();
    let request = generate(backend, &model, &context, &options, &api_key);
    let outcome = match &signal {
        Some(signal) => tokio::select! {
            biased;
            _ = signal.cancelled() => Err(ABORTED_MESSAGE.to_string()),
            r = request => r,
        },
        None => request.await,
    };
    let mut message = AssistantMessage {
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        timestamp: hoocode_ai_types::now_ms(),
        ..Default::default()
    };
    match outcome {
        Ok(image) => {
            message.content = vec![Content::Image(image)];
            message.stop_reason = StopReason::Stop;
            sender.push(AssistantMessageEvent::Done {
                message: message.clone(),
            });
        }
        Err(error) => {
            message.stop_reason = if signal.as_ref().is_some_and(AbortSignal::aborted) {
                StopReason::Aborted
            } else {
                StopReason::Error
            };
            message.error_message = Some(error);
            sender.push(AssistantMessageEvent::Error {
                error: message.clone(),
            });
        }
    }
    sender.end(Some(message));
}

/// The prompt and the source image (a data URL) of the last user message.
fn request_payload(model: &Model, context: &Context) -> Value {
    let user = context.messages.iter().rev().find_map(|m| match m {
        Message::User(user) => Some(user),
        _ => None,
    });
    let mut prompt = String::new();
    let mut image = None;
    match user.map(|u| &u.content) {
        Some(UserContent::Text(text)) => prompt = text.clone(),
        Some(UserContent::Blocks(blocks)) => {
            for block in blocks {
                match block {
                    Content::Text(text) => prompt.push_str(&text.text),
                    Content::Image(source) => {
                        image = Some(format!("data:{};base64,{}", source.media_type, source.data));
                    }
                    _ => {}
                }
            }
        }
        None => {}
    }
    let mut payload = Map::new();
    payload.insert("model".into(), Value::String(model.id.clone()));
    payload.insert("prompt".into(), Value::String(prompt));
    if let Some(image) = image {
        payload.insert("image".into(), Value::String(image));
    }
    Value::Object(payload)
}

async fn generate(
    backend: Backend,
    model: &Model,
    context: &Context,
    options: &SimpleStreamOptions,
    api_key: &str,
) -> Result<ImageContent, String> {
    let payload = request_payload(model, context);
    let payload = OnPayload::apply(options.on_payload.as_ref(), payload, model).await;
    let Value::Object(payload) = payload else {
        return Err("the image request is not a JSON object".into());
    };
    let timeout = options
        .timeout_ms
        .map_or(DEFAULT_TIMEOUT, Duration::from_millis);
    let client = hoocode_ai_util::tls::http_client_builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let call = Call {
        client,
        model,
        api_key,
        options,
    };
    match backend {
        Backend::Cloudflare => cloudflare::generate(&call, payload).await,
        Backend::Agnes => agnes::generate(&call, payload).await,
    }
}

/// The text field `key`, taken out of the payload.
fn take_text(payload: &mut Map<String, Value>, key: &str) -> Option<String> {
    match payload.remove(key) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}

/// An image of base64 data, its type read from the first bytes' encoding.
fn image_content(data: String) -> ImageContent {
    let media_type = if data.starts_with("/9j/") {
        "image/jpeg"
    } else if data.starts_with("UklGR") {
        "image/webp"
    } else {
        "image/png"
    };
    ImageContent {
        data,
        media_type: media_type.into(),
    }
}
