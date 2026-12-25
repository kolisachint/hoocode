//! Magic Hour (`docs.magichour.ai`). A job is POSTed to `text-to-video` or `image-to-video`
//! and read back from `video-projects/{id}`. A source picture is first PUT to a signed upload
//! URL, without the key.

use std::time::Duration;

use hoocode_ai_types::{
    AbortSignal, SignedUrl, VideoCost, VideoError, VideoJob, VideoPoll, VideoRequest, VideoSource,
    VideoState,
};
use serde_json::{json, Value};

use super::{redact, Call};
use crate::download::{pinned_client, Guard};

const UPLOAD_FAILED: &str = "image upload failed";

/// The longest the upload of the source picture may take.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

fn tool(image_to_video: bool) -> &'static str {
    if image_to_video {
        "image-to-video"
    } else {
        "text-to-video"
    }
}

fn credits(value: &Value) -> Option<VideoCost> {
    value.as_u64().map(VideoCost::Credits)
}

pub(super) async fn estimate(
    call: &Call<'_>,
    request: &VideoRequest,
    image_to_video: bool,
) -> Result<Option<VideoCost>, VideoError> {
    let seconds = request.seconds.to_string();
    let get = call.client.get(call.url("estimate/video")).query(&[
        ("tool", tool(image_to_video)),
        ("model", &call.endpoint.model.id),
        ("resolution", &request.resolution),
        ("end_seconds", &seconds),
        ("audio", "false"),
    ]);
    let reply = call.send(get).await.map_err(super::Refusal::read)?;
    Ok(credits(&reply["estimated_credits"]))
}

pub(super) async fn create(
    call: &Call<'_>,
    request: VideoRequest,
    abort: &AbortSignal,
    guard: Guard,
) -> Result<VideoJob, VideoError> {
    let cancelled = || VideoError {
        message: "cancelled before it was sent".into(),
        cancelled: true,
        ..VideoError::default()
    };
    if abort.aborted() {
        return Err(cancelled());
    }
    let mut body = json!({
        "name": request.name,
        "model": call.endpoint.model.id,
        "resolution": request.resolution,
        "end_seconds": request.seconds,
        "audio": false,
        "style": {"prompt": request.prompt},
    });
    let image_to_video = request.source.is_some();
    match request.source {
        Some(source) => {
            let path = tokio::select! {
                path = upload(call, source, guard) => path?,
                _ = abort.cancelled() => return Err(cancelled()),
            };
            body["assets"] = json!({"image_file_path": path});
        }
        // Only text-to-video has a shape: image-to-video follows its source.
        None => {
            if let Some(ratio) = request.aspect_ratio {
                body["aspect_ratio"] = ratio.into();
            }
        }
    }
    if abort.aborted() {
        return Err(cancelled());
    }
    let post = call
        .client
        .post(call.url(tool(image_to_video)))
        .header("Idempotency-Key", request.idempotency_key)
        .json(&body);
    let reply = call.send(post).await.map_err(super::Refusal::create)?;
    let id = reply["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| VideoError {
            message: "the video provider's reply had no job id".into(),
            may_have_created: true,
            ..VideoError::default()
        })?;
    Ok(VideoJob {
        id: id.to_owned(),
        cost: credits(&reply["credits_charged"]),
    })
}

/// Uploads the source picture and returns the provider's path for it.
async fn upload(call: &Call<'_>, source: VideoSource, guard: Guard) -> Result<String, VideoError> {
    let extension = match source.media_type.as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        other => {
            return Err(VideoError::refused(format!(
                "{UPLOAD_FAILED}: {other} is not a PNG, JPEG or WebP image"
            )))
        }
    };
    let post = call
        .client
        .post(call.url("files/upload-urls"))
        .json(&json!({"items": [{"type": "image", "extension": extension}]}));
    // Nothing is made yet, whatever goes wrong here.
    let reply = call
        .send(post)
        .await
        .map_err(|r| VideoError::refused(format!("{UPLOAD_FAILED}: {}", r.message)))?;
    let item = &reply["items"][0];
    let (Some(url), Some(path)) = (item["upload_url"].as_str(), item["file_path"].as_str()) else {
        return Err(VideoError::refused(format!(
            "{UPLOAD_FAILED}: the reply had no upload URL"
        )));
    };
    put(url, source, guard)
        .await
        .map_err(|message| VideoError::refused(redact(&message, &call.endpoint.api_key)))?;
    Ok(path.to_owned())
}

/// PUTs the raw bytes to the signed URL: the same checks as a download, no key, no headers of
/// ours and no redirects. The reply's body is not read into the error: it can echo the URL.
async fn put(url: &str, source: VideoSource, guard: Guard) -> Result<(), String> {
    let url =
        reqwest::Url::parse(url).map_err(|_| format!("{UPLOAD_FAILED}: the URL does not parse"))?;
    let addresses = guard.check(&url, UPLOAD_FAILED).await?;
    let client = pinned_client(&url, &addresses, UPLOAD_TIMEOUT)
        .map_err(|e| format!("{UPLOAD_FAILED}: {e}"))?;
    let response = client
        .put(url)
        .header("Content-Type", source.media_type)
        .body(source.bytes)
        .send()
        .await
        .map_err(|e| format!("{UPLOAD_FAILED}: {}", e.without_url()))?;
    if !response.status().is_success() {
        return Err(format!(
            "{UPLOAD_FAILED}: HTTP {}",
            response.status().as_u16()
        ));
    }
    Ok(())
}

pub(super) async fn poll(call: &Call<'_>, id: &str) -> Result<VideoPoll, VideoError> {
    let get = call.client.get(call.url(&format!("video-projects/{id}")));
    let reply = call.send(get).await.map_err(super::Refusal::read)?;
    let state = match reply["status"].as_str().unwrap_or_default() {
        "queued" => VideoState::Queued,
        "rendering" => VideoState::Rendering,
        "complete" => {
            let url = reply["downloads"][0]["url"]
                .as_str()
                .filter(|u| !u.is_empty())
                .ok_or_else(|| VideoError {
                    message: "the finished video has no download URL yet".into(),
                    transient: true,
                    ..VideoError::default()
                })?;
            VideoState::Complete {
                url: SignedUrl(url.to_owned()),
            }
        }
        "error" => {
            let error = &reply["error"];
            let said = error["message"]
                .as_str()
                .or_else(|| error.as_str())
                .unwrap_or_default();
            VideoState::Failed(call.redact(said))
        }
        "canceled" => VideoState::Canceled,
        other => {
            return Err(VideoError {
                message: call.redact(&format!("unknown job status \"{other}\"")),
                transient: true,
                ..VideoError::default()
            })
        }
    };
    Ok(VideoPoll {
        state,
        cost: credits(&reply["credits_charged"]),
    })
}
