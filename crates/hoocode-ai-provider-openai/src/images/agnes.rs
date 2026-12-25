//! Agnes AI: JSON POSTed to `images/generations`, answered with `data[0].b64_json`,
//! or a URL that is downloaded without the key.

use base64::Engine as _;
use futures_util::StreamExt;
use hoocode_ai_types::ImageContent;
use serde_json::{json, Map, Value};

use super::{image_content, take_text, transport_error, Call};

/// The most bytes read from a result URL.
const DOWNLOAD_MAX: usize = 20 * 1024 * 1024;

pub(super) async fn generate(
    call: &Call<'_>,
    payload: Map<String, Value>,
) -> Result<ImageContent, String> {
    let url = format!(
        "{}/images/generations",
        call.model.base_url.trim_end_matches('/')
    );
    let request = call.client.post(url).json(&body(payload));
    let reply = call.send(request).await?;
    let first = &reply["data"][0];
    if let Some(data) = first["b64_json"].as_str().filter(|d| !d.is_empty()) {
        return Ok(image_content(data.to_string()));
    }
    match first["url"].as_str().filter(|u| !u.is_empty()) {
        Some(url) => download(call, url).await,
        None => Err("the reply had no image".into()),
    }
}

/// The wire body. The reply format goes in `extra_body`, never at the top level; a
/// new image also needs `return_base64`.
fn body(mut payload: Map<String, Value>) -> Value {
    let source = take_text(&mut payload, "image");
    if let Some(ratio) = take_text(&mut payload, "aspect_ratio") {
        payload.insert("ratio".into(), ratio.into());
    }
    payload.insert("size".into(), "1K".into());
    let mut extra = json!({"response_format": "b64_json"});
    match source {
        Some(source) => extra["image"] = json!([source]),
        None => {
            payload.insert("return_base64".into(), true.into());
        }
    }
    payload.insert("extra_body".into(), extra);
    Value::Object(payload)
}

/// Fetches a result URL: https only (redirects too), no key, at most [`DOWNLOAD_MAX`].
async fn download(call: &Call<'_>, url: &str) -> Result<ImageContent, String> {
    if !url.starts_with("https://") {
        return Err("the image URL in the reply is not https".into());
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .timeout(super::DEFAULT_TIMEOUT)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| transport_error(&e.without_url()))?;
    if !response.status().is_success() {
        return Err(format!(
            "HTTP {} while downloading the image from {}",
            response.status().as_u16(),
            call.model.provider
        ));
    }
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|e| transport_error(&e.without_url()))?;
        if bytes.len() + chunk.len() > DOWNLOAD_MAX {
            return Err("the image at the reply's URL is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(image_content(
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
}
