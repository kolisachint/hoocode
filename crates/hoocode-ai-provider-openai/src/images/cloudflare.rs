//! Cloudflare Workers AI: a multipart form POSTed to
//! `accounts/{account}/ai/run/{model}`, answered with `result.image` (base64).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use base64::Engine as _;
use hoocode_ai_types::ImageContent;
use serde_json::{Map, Value};

use super::{image_content, take_text, Call};

/// What `baseUrl` holds in place of the account id.
const ACCOUNT_PLACEHOLDER: &str = "{CLOUDFLARE_ACCOUNT_ID}";

const ACCOUNT_VAR: &str = "CLOUDFLARE_ACCOUNT_ID";

/// The output size for each aspect ratio.
const SIZES: [(&str, u32, u32); 5] = [
    ("1:1", 1024, 1024),
    ("3:2", 1536, 1024),
    ("2:3", 1024, 1536),
    ("16:9", 1824, 1024),
    ("9:16", 1024, 1824),
];

pub(super) async fn generate(
    call: &Call<'_>,
    mut payload: Map<String, Value>,
) -> Result<ImageContent, String> {
    // The model is part of the URL, not a form field.
    payload.remove("model");
    // The pixels come from the ratio; there is no resolution field.
    payload.remove("size");
    if let Some(ratio) = take_text(&mut payload, "aspect_ratio") {
        if let Some((_, width, height)) = SIZES.iter().find(|(r, ..)| *r == ratio) {
            payload.insert("width".into(), (*width).into());
            payload.insert("height".into(), (*height).into());
        }
    }
    let source = take_text(&mut payload, "image")
        .map(|url| decode_data_url(&url))
        .transpose()?;

    let base = base_url(call).await?;
    let url = format!("{}/{}", base.trim_end_matches('/'), call.model.id);
    let boundary = boundary();
    let body = multipart(&boundary, &payload, source.as_ref());
    let request = call
        .client
        .post(url)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    let reply = call.send(request).await?;
    match reply["result"]["image"].as_str() {
        Some(data) if !data.is_empty() => Ok(image_content(data.to_string())),
        _ => Err("the reply had no image".into()),
    }
}

fn decode_data_url(url: &str) -> Result<(String, Vec<u8>), String> {
    let (mime, data) = url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .ok_or("the source image is not a base64 data URL")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("the source image is not valid base64: {e}"))?;
    Ok((mime.to_string(), bytes))
}

fn boundary() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("hoocode-{nanos:x}-{:x}", std::process::id())
}

/// The form: one text field per payload entry, then `input_image_0` for an edit.
fn multipart(
    boundary: &str,
    fields: &Map<String, Value>,
    source: Option<&(String, Vec<u8>)>,
) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        let value = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some((mime, bytes)) = source {
        let extension = mime.rsplit('/').next().unwrap_or("png");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"input_image_0\"; filename=\"input.{extension}\"\r\nContent-Type: {mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// The model's base URL with the account id filled in: `CLOUDFLARE_ACCOUNT_ID`, else
/// the one account the token can list (looked up once per process and token).
async fn base_url(call: &Call<'_>) -> Result<String, String> {
    let base = &call.model.base_url;
    if !base.contains(ACCOUNT_PLACEHOLDER) {
        return Ok(base.clone());
    }
    let account = match std::env::var(ACCOUNT_VAR).ok().filter(|v| !v.is_empty()) {
        Some(account) => account,
        None => discovered_account(call).await?,
    };
    Ok(base.replace(ACCOUNT_PLACEHOLDER, &account))
}

async fn discovered_account(call: &Call<'_>) -> Result<String, String> {
    static CACHE: OnceLock<Mutex<HashMap<u64, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    let base = &call.model.base_url;
    let root = base
        .split_once("/accounts/")
        .map(|(root, _)| root)
        .ok_or_else(|| format!("set {ACCOUNT_VAR}: the base URL has no /accounts/ part"))?;
    let mut hasher = DefaultHasher::new();
    (root, call.api_key).hash(&mut hasher);
    let key = hasher.finish();
    if let Some(found) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(found.clone());
    }
    let request = call.client.get(format!("{root}/accounts"));
    // A scoped token may be refused the list: that is not a failed login.
    let reply = call.send(request).await.map_err(|error| {
        if error.starts_with("HTTP 403") {
            format!("set {ACCOUNT_VAR}: this token is not allowed to list accounts")
        } else {
            error
        }
    })?;
    let account = only_account(&reply)?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, account.clone());
    Ok(account)
}

/// The id in a `GET /accounts` reply that lists exactly one account.
fn only_account(reply: &Value) -> Result<String, String> {
    let accounts = reply["result"].as_array().map(Vec::as_slice);
    match accounts.unwrap_or_default() {
        [account] => account["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("set {ACCOUNT_VAR}: the account has no id")),
        [] => Err(format!(
            "the token lists no Cloudflare account. Set {ACCOUNT_VAR}."
        )),
        _ => Err(format!(
            "the token lists more than one Cloudflare account. Set {ACCOUNT_VAR}."
        )),
    }
}
