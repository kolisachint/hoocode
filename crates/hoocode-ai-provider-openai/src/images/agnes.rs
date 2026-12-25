//! Agnes AI: JSON POSTed to `images/generations`, answered with `data[0].b64_json`,
//! or a URL that is downloaded without the key (see `crate::download`).

use base64::Engine as _;
use hoocode_ai_types::ImageContent;
use serde_json::{json, Map, Value};

use super::{image_content, take_text, Call, DOWNLOAD};
use crate::download::{download, Guard};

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
        Some(url) => {
            let bytes = download(url, Guard::PUBLIC, DOWNLOAD).await?;
            Ok(image_content(
                base64::engine::general_purpose::STANDARD.encode(bytes),
            ))
        }
        None => Err("the reply had no image".into()),
    }
}

/// The wire body. `size` is 1K unless the payload asks for more. The reply format goes in `extra_body`, never at the top level; a
/// new image also needs `return_base64`.
fn body(mut payload: Map<String, Value>) -> Value {
    let source = take_text(&mut payload, "image");
    if let Some(ratio) = take_text(&mut payload, "aspect_ratio") {
        payload.insert("ratio".into(), ratio.into());
    }
    let size = take_text(&mut payload, "size").unwrap_or_else(|| "1K".into());
    payload.insert("size".into(), size.into());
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
