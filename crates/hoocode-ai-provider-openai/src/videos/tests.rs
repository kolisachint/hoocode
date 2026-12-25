//! The video backend against scripted servers: one for the API, one for the storage the
//! signed URLs point at.

use hoocode_ai_stream::testing::{serve_script, Recorded, ScriptedServer};
use hoocode_ai_types::{
    AbortSignal, Model, ModelCost, SignedUrl, VideoCost, VideoError, VideoRequest, VideoSource,
    VideoState,
};
use serde_json::{json, Value};

use super::{create_guarded, download_guarded, estimate, poll, Endpoint};
use crate::download::Guard;

const OK: &str = "HTTP/1.1 200 OK";
const JSON: &str = "application/json";
const KEY: &str = "mh-secret-key";

/// Plain http on loopback, for the scripted storage.
const LOCAL: Guard = Guard {
    https_only: false,
    allow_loopback: true,
};

fn endpoint(server: &ScriptedServer) -> Endpoint {
    Endpoint {
        model: Model {
            id: "ltx-2.5".into(),
            name: "LTX 2.5".into(),
            api: "magic-hour-videos".into(),
            provider: "magic-hour".into(),
            base_url: format!("{}/v1", server.base_url),
            reasoning: false,
            thinking_level_map: None,
            input: vec!["text".into(), "image".into()],
            cost: ModelCost::default(),
            context_window: 8192,
            max_tokens: 8192,
            headers: None,
            compat: None,
        },
        api_key: KEY.into(),
        headers: Default::default(),
    }
}

fn request(source: Option<VideoSource>) -> VideoRequest {
    VideoRequest {
        name: "vid-1".into(),
        prompt: "a fox".into(),
        seconds: 5,
        resolution: "480p".into(),
        aspect_ratio: Some("16:9".into()),
        source,
        idempotency_key: "idem-1".into(),
    }
}

fn png() -> VideoSource {
    VideoSource {
        bytes: b"\x89PNG-bytes".to_vec(),
        media_type: "image/png".into(),
    }
}

fn run<T: Send + 'static>(future: impl std::future::Future<Output = T> + Send + 'static) -> T {
    hoocode_runtime::block_on_entry(future)
}

fn create(
    endpoint: Endpoint,
    request: VideoRequest,
) -> Result<hoocode_ai_types::VideoJob, VideoError> {
    run(async move { create_guarded(&endpoint, request, &AbortSignal::new(), LOCAL).await })
}

fn no_secret(text: &str) {
    assert!(!text.contains(KEY), "{text}");
    assert!(!text.contains("://"), "{text}");
    assert!(!text.contains("sig="), "{text}");
}

#[test]
fn text_to_video_posts_one_body_with_the_idempotency_key() {
    let api = serve_script(vec![(
        OK,
        JSON,
        r#"{"id":"job_1","estimated_frame_cost":120,"credits_charged":120}"#,
    )]);
    let job = create(endpoint(&api), request(None)).expect("created");
    assert_eq!(job.id, "job_1");
    assert_eq!(job.cost, Some(VideoCost::Credits(120)));
    let sent = api.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].path, "/v1/text-to-video");
    assert_eq!(sent[0].header("idempotency-key"), Some("idem-1"));
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer mh-secret-key")
    );
    assert_eq!(
        sent[0].json(),
        json!({
            "name": "vid-1", "model": "ltx-2.5", "resolution": "480p",
            "aspect_ratio": "16:9", "end_seconds": 5, "audio": false,
            "style": {"prompt": "a fox"},
        })
    );
}

#[test]
fn image_to_video_uploads_without_the_key_and_has_no_aspect_ratio() {
    let storage = serve_script(vec![(OK, "text/plain", "")]);
    let upload = format!(
        r#"{{"items":[{{"upload_url":"{}/put?sig=s3cret","file_path":"api-assets/1.png"}}]}}"#,
        storage.base_url
    );
    let api = serve_script(vec![
        (OK, JSON, upload.as_str()),
        (OK, JSON, r#"{"id":"job_2","credits_charged":120}"#),
    ]);
    let job = create(endpoint(&api), request(Some(png()))).expect("created");
    assert_eq!(job.id, "job_2");

    let sent = api.requests();
    assert_eq!(sent[0].path, "/v1/files/upload-urls");
    assert_eq!(
        sent[0].json(),
        json!({"items": [{"type": "image", "extension": "png"}]})
    );
    assert_eq!(sent[1].path, "/v1/image-to-video");
    let body = sent[1].json();
    assert_eq!(
        body["assets"],
        json!({"image_file_path": "api-assets/1.png"})
    );
    assert_eq!(body.get("aspect_ratio"), None::<&Value>);

    let put: Vec<Recorded> = storage.requests();
    assert_eq!(put.len(), 1);
    assert_eq!(put[0].path, "/put?sig=s3cret");
    assert_eq!(put[0].header("content-type"), Some("image/png"));
    assert_eq!(put[0].header("authorization"), None);
    assert!(put[0].body.ends_with("PNG-bytes"));
}

#[test]
fn a_refused_upload_makes_no_job_and_names_no_url() {
    let storage = serve_script(vec![(
        "HTTP/1.1 403 Forbidden",
        "text/xml",
        "<Error>sig=s3cret</Error>",
    )]);
    let upload = format!(
        r#"{{"items":[{{"upload_url":"{}/put?sig=s3cret","file_path":"f"}}]}}"#,
        storage.base_url
    );
    let api = serve_script(vec![(OK, JSON, upload.as_str())]);
    let error = create(endpoint(&api), request(Some(png()))).unwrap_err();
    assert_eq!(error.message, "image upload failed: HTTP 403");
    assert!(!error.may_have_created);
    assert_eq!(api.requests().len(), 1, "no create call");
}

#[test]
fn an_upload_url_on_a_private_address_or_plain_http_is_refused() {
    for url in [
        "http://93.184.216.34/put",
        "https://10.0.0.1/put?sig=s3cret",
    ] {
        let upload = format!(r#"{{"items":[{{"upload_url":"{url}","file_path":"f"}}]}}"#);
        let api = serve_script(vec![(OK, JSON, upload.as_str())]);
        let target = endpoint(&api);
        let error = run(async move {
            create_guarded(
                &target,
                request(Some(png())),
                &AbortSignal::new(),
                Guard::PUBLIC,
            )
            .await
        })
        .unwrap_err();
        assert!(error.message.starts_with("image upload failed:"), "{error}");
        no_secret(&error.message);
        assert_eq!(api.requests().len(), 1);
    }
}

#[test]
fn a_create_is_sent_once_and_says_whether_it_may_have_charged() {
    for (status, may) in [
        ("HTTP/1.1 400 Bad Request", false),
        ("HTTP/1.1 401 Unauthorized", false),
        ("HTTP/1.1 429 Too Many Requests", false),
        ("HTTP/1.1 500 Internal Server Error", true),
        ("HTTP/1.1 503 Service Unavailable", true),
        ("HTTP/1.1 409 Conflict", true),
        ("HTTP/1.1 307 Temporary Redirect", true),
    ] {
        let api = serve_script(vec![(status, JSON, r#"{"message":"no"}"#)]);
        let error = create(endpoint(&api), request(None)).unwrap_err();
        assert_eq!(error.may_have_created, may, "{status}: {error}");
        assert_eq!(api.requests().len(), 1, "{status}");
    }
    let api = serve_script(vec![(OK, JSON, "{}")]);
    let error = create(endpoint(&api), request(None)).unwrap_err();
    assert!(error.may_have_created, "a reply without an id: {error}");
}

#[test]
fn an_unreachable_api_made_no_job() {
    let api = serve_script(Vec::new());
    let mut target = endpoint(&api);
    target.model.base_url = "http://127.0.0.1:1/v1".into();
    let error = create(target, request(None)).unwrap_err();
    assert!(!error.may_have_created, "{error}");
    no_secret(&error.message);
}

#[test]
fn an_abort_before_the_create_sends_nothing() {
    let api = serve_script(Vec::new());
    let target = endpoint(&api);
    let error = run(async move {
        let abort = AbortSignal::new();
        abort.abort();
        create_guarded(&target, request(None), &abort, LOCAL).await
    })
    .unwrap_err();
    assert!(error.cancelled);
    assert!(api.requests().is_empty());
}

#[test]
fn a_provider_message_loses_the_key_and_urls() {
    let api = serve_script(vec![(
        "HTTP/1.1 400 Bad Request",
        JSON,
        r#"{"message":"key mh-secret-key refused, see https://x.test/a?sig=1"}"#,
    )]);
    let error = create(endpoint(&api), request(None)).unwrap_err();
    assert_eq!(error.message, "HTTP 400: key [key] refused, see [url]");
}

#[test]
fn estimate_asks_with_the_request_and_reads_credits() {
    let api = serve_script(vec![(OK, JSON, r#"{"estimated_credits":24}"#)]);
    let target = endpoint(&api);
    let cost = run(async move { estimate(&target, &request(None), true).await }).unwrap();
    assert_eq!(cost, Some(VideoCost::Credits(24)));
    assert_eq!(
        api.requests()[0].path,
        "/v1/estimate/video?tool=image-to-video&model=ltx-2.5&resolution=480p&end_seconds=5&audio=false"
    );
}

#[test]
fn poll_reads_each_status() {
    let complete = r#"{"status":"complete","credits_charged":120,"downloads":[{"url":"https://cdn.test/v.mp4?sig=s3cret"}]}"#;
    let api = serve_script(vec![
        (OK, JSON, r#"{"status":"queued","credits_charged":120}"#),
        (OK, JSON, r#"{"status":"rendering"}"#),
        (OK, JSON, complete),
        (
            OK,
            JSON,
            r#"{"status":"error","credits_charged":0,"error":{"message":"gpu fell over"}}"#,
        ),
        (OK, JSON, r#"{"status":"canceled"}"#),
        ("HTTP/1.1 503 Service Unavailable", JSON, "{}"),
        ("HTTP/1.1 404 Not Found", JSON, "{}"),
    ]);
    let target = endpoint(&api);
    let ask = || {
        let target = target.clone();
        run(async move { poll(&target, "job_1").await })
    };
    assert_eq!(ask().unwrap().state, VideoState::Queued);
    assert_eq!(ask().unwrap().state, VideoState::Rendering);
    let done = ask().unwrap();
    assert!(!format!("{done:?}").contains("sig="), "{done:?}");
    assert_eq!(
        done.state,
        VideoState::Complete {
            url: SignedUrl("https://cdn.test/v.mp4?sig=s3cret".into())
        }
    );
    let failed = ask().unwrap();
    assert_eq!(failed.state, VideoState::Failed("gpu fell over".into()));
    assert_eq!(failed.cost, Some(VideoCost::Credits(0)));
    assert_eq!(ask().unwrap().state, VideoState::Canceled);
    assert!(ask().unwrap_err().transient);
    assert!(!ask().unwrap_err().transient);
    assert_eq!(api.requests()[0].path, "/v1/video-projects/job_1");
}

#[test]
fn a_job_id_that_is_not_one_is_never_sent() {
    let api = serve_script(Vec::new());
    let target = endpoint(&api);
    let error = run(async move { poll(&target, "../files").await }).unwrap_err();
    assert!(error.message.contains("not valid"));
    assert!(api.requests().is_empty());
}

#[test]
fn the_download_has_no_key_and_never_reaches_a_private_address() {
    let storage = serve_script(vec![(OK, "video/mp4", "....ftypisom")]);
    let url = SignedUrl(format!("{}/v.mp4?sig=s3cret", storage.base_url));
    let target = url.clone();
    let bytes = run(async move { download_guarded(&target, LOCAL).await }).unwrap();
    assert_eq!(bytes, b"....ftypisom");
    assert_eq!(storage.requests()[0].header("authorization"), None);

    let error = run(async move { download_guarded(&url, Guard::PUBLIC).await }).unwrap_err();
    assert!(
        error.message.starts_with("video download failed:"),
        "{error}"
    );
    no_secret(&error.message);
}

#[test]
fn a_refused_or_missing_file_is_not_worth_another_try() {
    for (status, transient) in [
        ("HTTP/1.1 403 Forbidden", false),
        ("HTTP/1.1 404 Not Found", false),
        ("HTTP/1.1 503 Service Unavailable", true),
    ] {
        let storage = serve_script(vec![(status, "text/plain", "no")]);
        let url = SignedUrl(format!("{}/v.mp4?sig=s3cret", storage.base_url));
        let error = run(async move { download_guarded(&url, LOCAL).await }).unwrap_err();
        assert_eq!(error.transient, transient, "{status}: {error}");
        no_secret(&error.message);
    }
}
