//! The image backends against a scripted server.

use hoocode_ai_stream::testing::{serve_script, Recorded};
use hoocode_ai_types::{
    AssistantMessage, Content, Context, ImageContent, Message, Model, ModelCost, OnPayload,
    SimpleStreamOptions, StopReason, TextContent, UserContent, UserMessage,
};
use serde_json::{json, Value};

use super::DOWNLOAD;
use crate::download::{download, Guard};

const OK: &str = "HTTP/1.1 200 OK";
const JSON: &str = "application/json";

fn model(api: &str, provider: &str, base_url: String) -> Model {
    Model {
        id: "m1".into(),
        name: "M".into(),
        api: api.into(),
        provider: provider.into(),
        base_url,
        reasoning: false,
        thinking_level_map: None,
        input: vec!["text".into(), "image".into()],
        cost: ModelCost::default(),
        context_window: 8192,
        max_tokens: 8192,
        headers: None,
        compat: None,
    }
}

fn context(source: Option<&str>) -> Context {
    let mut blocks = Vec::new();
    if let Some(data) = source {
        blocks.push(Content::Image(ImageContent {
            data: data.into(),
            media_type: "image/png".into(),
        }));
    }
    blocks.push(Content::Text(TextContent::new("a fox")));
    Context::new(
        "system".into(),
        vec![Message::User(UserMessage {
            content: UserContent::Blocks(blocks),
            timestamp: 0,
        })],
        Vec::new(),
    )
}

/// Options that ask for 16:9, as the `Image` tool's hook does.
fn options(key: &str) -> SimpleStreamOptions {
    sized_options(key, None)
}

/// [`options`] that also ask for `size`.
fn sized_options(key: &str, size: Option<&'static str>) -> SimpleStreamOptions {
    SimpleStreamOptions {
        api_key: Some(key.into()),
        on_payload: Some(OnPayload::sync(move |payload: &Value, _: &Model| {
            let mut payload = payload.clone();
            payload["aspect_ratio"] = json!("16:9");
            if let Some(size) = size {
                payload["size"] = json!(size);
            }
            Some(payload)
        })),
        ..Default::default()
    }
}

fn run(model: Model, source: Option<&str>, key: &str) -> AssistantMessage {
    super::stream(model, context(source), options(key))
        .expect("the request starts")
        .result_blocking()
}

fn image(message: &AssistantMessage) -> (&str, &str) {
    match message.content.first() {
        Some(Content::Image(image)) => (&image.data, &image.media_type),
        _ => panic!("no image: {:?}", message.error_message),
    }
}

fn has_field(request: &Recorded, name: &str, value: &str) -> bool {
    request
        .body
        .contains(&format!("name=\"{name}\"\r\n\r\n{value}\r\n"))
}

#[test]
fn cloudflare_sends_a_form_and_reads_the_image() {
    let server = serve_script(vec![(OK, JSON, r#"{"result":{"image":"/9j/AA"}}"#)]);
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        server.base_url.clone(),
    );
    // "aGVsbG8=" is "hello": the source goes as bytes, not as base64.
    let message = run(model, Some("aGVsbG8="), "token");
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(image(&message), ("/9j/AA", "image/jpeg"));
    let request = &server.requests()[0];
    assert_eq!(request.path, "/m1");
    assert_eq!(request.header("authorization"), Some("Bearer token"));
    assert!(has_field(request, "prompt", "a fox"), "{}", request.body);
    assert!(has_field(request, "width", "1824"), "{}", request.body);
    assert!(has_field(request, "height", "1024"), "{}", request.body);
    assert!(request.body.contains("name=\"input_image_0\""));
    assert!(request
        .body
        .contains("Content-Type: image/png\r\n\r\nhello\r\n"));
    assert!(!request.body.contains("name=\"model\""));
}

#[test]
fn cloudflare_finds_the_one_account_of_the_token() {
    let server = serve_script(vec![
        (OK, JSON, r#"{"result":[{"id":"acct1"}]}"#),
        (OK, JSON, r#"{"result":{"image":"/9j/AA"}}"#),
        (OK, JSON, r#"{"result":{"image":"/9j/AA"}}"#),
    ]);
    let base = format!(
        "{}/client/v4/accounts/{{CLOUDFLARE_ACCOUNT_ID}}/ai/run",
        server.base_url
    );
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        base,
    );
    // The env override would skip the lookup.
    if std::env::var_os("CLOUDFLARE_ACCOUNT_ID").is_some() {
        return;
    }
    run(model.clone(), None, "lookup-token");
    run(model, None, "lookup-token");
    let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            "/client/v4/accounts",
            "/client/v4/accounts/acct1/ai/run/m1",
            "/client/v4/accounts/acct1/ai/run/m1",
        ]
    );
}

#[test]
fn cloudflare_names_the_account_variable_when_the_token_has_two() {
    let server = serve_script(vec![(OK, JSON, r#"{"result":[{"id":"a"},{"id":"b"}]}"#)]);
    let base = format!(
        "{}/client/v4/accounts/{{CLOUDFLARE_ACCOUNT_ID}}/ai/run",
        server.base_url
    );
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        base,
    );
    if std::env::var_os("CLOUDFLARE_ACCOUNT_ID").is_some() {
        return;
    }
    let message = run(model, None, "two-accounts");
    assert_eq!(message.stop_reason, StopReason::Error);
    let error = message.error_message.unwrap_or_default();
    assert!(error.contains("CLOUDFLARE_ACCOUNT_ID"), "{error}");
}

#[test]
fn cloudflare_refuses_a_global_api_key() {
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        "http://127.0.0.1:0".into(),
    );
    let error = super::stream(model, context(None), options("cfk_abc"))
        .err()
        .expect("refused");
    assert!(error.to_string().contains("Global API key"), "{error}");
}

#[test]
fn a_refused_request_names_status_code_and_message() {
    let server = serve_script(vec![(
        "HTTP/1.1 429 Too Many Requests",
        JSON,
        r#"{"success":false,"errors":[{"code":3036,"message":"daily allocation used"}]}"#,
    )]);
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        server.base_url.clone(),
    );
    let message = run(model, None, "token");
    assert_eq!(message.stop_reason, StopReason::Error);
    assert_eq!(
        message.error_message.as_deref(),
        Some("HTTP 429: 3036 daily allocation used")
    );
}

#[test]
fn agnes_asks_for_base64_and_reads_it() {
    let reply = r#"{"data":[{"url":"https://x.invalid/a.png","b64_json":"iVBORw0"}]}"#;
    let server = serve_script(vec![(OK, JSON, reply), (OK, JSON, reply)]);
    let model = model("agnes-images", "agnes", server.base_url.clone());
    let message = run(model.clone(), None, "k");
    assert_eq!(image(&message), ("iVBORw0", "image/png"));
    run(model, Some("aGVsbG8="), "k");
    let requests = server.requests();
    assert_eq!(requests[0].path, "/images/generations");
    assert_eq!(
        requests[0].json(),
        json!({
            "model": "m1", "prompt": "a fox", "size": "1K", "ratio": "16:9",
            "return_base64": true, "extra_body": {"response_format": "b64_json"},
        })
    );
    assert_eq!(
        requests[1].json(),
        json!({
            "model": "m1", "prompt": "a fox", "size": "1K", "ratio": "16:9",
            "extra_body": {
                "response_format": "b64_json",
                "image": ["data:image/png;base64,aGVsbG8="],
            },
        })
    );
}

#[test]
fn agnes_sends_the_asked_size_with_and_without_a_source() {
    let reply = r#"{"data":[{"b64_json":"iVBORw0"}]}"#;
    for (asked, sent) in [
        (None, "1K"),
        (Some("1K"), "1K"),
        (Some("2K"), "2K"),
        (Some("4K"), "4K"),
    ] {
        let server = serve_script(vec![(OK, JSON, reply), (OK, JSON, reply)]);
        let model = model("agnes-images", "agnes", server.base_url.clone());
        for source in [None, Some("aGVsbG8=")] {
            super::stream(model.clone(), context(source), sized_options("k", asked))
                .expect("the request starts")
                .result_blocking();
        }
        let requests = server.requests();
        assert_eq!(
            requests[0].json(),
            json!({
                "model": "m1", "prompt": "a fox", "size": sent, "ratio": "16:9",
                "return_base64": true, "extra_body": {"response_format": "b64_json"},
            })
        );
        assert_eq!(
            requests[1].json(),
            json!({
                "model": "m1", "prompt": "a fox", "size": sent, "ratio": "16:9",
                "extra_body": {
                    "response_format": "b64_json",
                    "image": ["data:image/png;base64,aGVsbG8="],
                },
            })
        );
    }
}

#[test]
fn cloudflare_never_sends_a_size_field() {
    let server = serve_script(vec![(OK, JSON, r#"{"result":{"image":"/9j/AA"}}"#)]);
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        server.base_url.clone(),
    );
    super::stream(model, context(None), sized_options("token", Some("1K")))
        .expect("the request starts")
        .result_blocking();
    let request = &server.requests()[0];
    assert!(!request.body.contains("name=\"size\""), "{}", request.body);
    assert!(has_field(request, "width", "1824"), "{}", request.body);
}

#[test]
fn agnes_never_downloads_over_plain_http() {
    let reply = r#"{"data":[{"url":"http://127.0.0.1:1/a.png"}]}"#;
    let server = serve_script(vec![(OK, JSON, reply)]);
    let model = model("agnes-images", "agnes", server.base_url.clone());
    let message = run(model, None, "k");
    assert_eq!(
        message.error_message.as_deref(),
        Some("image download failed: the URL is not https")
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_refused_account_list_says_to_set_the_variable() {
    let server = serve_script(vec![(
        "HTTP/1.1 403 Forbidden",
        JSON,
        r#"{"errors":[{"code":10000,"message":"Authentication error"}]}"#,
    )]);
    let base = format!(
        "{}/client/v4/accounts/{{CLOUDFLARE_ACCOUNT_ID}}/ai/run",
        server.base_url
    );
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        base,
    );
    if std::env::var_os("CLOUDFLARE_ACCOUNT_ID").is_some() {
        return;
    }
    let error = run(model, None, "scoped").error_message.unwrap_or_default();
    assert_eq!(
        error,
        "set CLOUDFLARE_ACCOUNT_ID: this token is not allowed to list accounts"
    );
}

#[test]
fn a_transport_error_does_not_name_the_url() {
    let model = model(
        "cloudflare-workers-ai-images",
        "cloudflare-workers-ai",
        "http://127.0.0.1:1/accounts/secret-account/ai/run".into(),
    );
    let error = run(model, None, "token").error_message.unwrap_or_default();
    assert!(
        error.starts_with("connection to the image provider failed"),
        "{error}"
    );
    assert!(!error.contains("secret-account"), "{error}");
}

#[test]
fn a_reply_past_the_cap_is_refused() {
    let server = serve_script(vec![(OK, JSON, "0123456789"), (OK, JSON, "0123456789")]);
    let url = server.base_url.clone();
    hoocode_runtime::block_on_entry(async move {
        let client = hoocode_ai_util::tls::http_client_builder().build().unwrap();
        let fits = client.get(&url).send().await.unwrap();
        assert_eq!(super::read_capped(fits, 10).await.unwrap().len(), 10);
        let over = client.get(&url).send().await.unwrap();
        let error = super::read_capped(over, 9).await.unwrap_err();
        assert!(error.contains("too large"), "{error}");
    });
}

/// `--ca-cert` and friends work only through the shared client builder.
#[test]
fn every_client_comes_from_the_shared_builder() {
    for source in [
        include_str!("mod.rs"),
        include_str!("../download.rs"),
        include_str!("agnes.rs"),
        include_str!("cloudflare.rs"),
    ] {
        assert!(!source.contains("reqwest::Client::builder"));
        assert!(!source.contains("reqwest::Client::new"));
    }
}

#[test]
fn a_download_never_reaches_a_private_address() {
    hoocode_runtime::block_on_entry(async {
        for url in [
            "https://127.0.0.1/a.png",
            "https://localhost/a.png",
            "https://10.0.0.1/a.png",
            "https://169.254.169.254/latest",
            "https://[::1]/a.png",
            "https://[fd00::1]/a.png",
        ] {
            let error = download(url, Guard::PUBLIC, DOWNLOAD).await.unwrap_err();
            assert!(error.contains("address"), "{url}: {error}");
        }
    });
}

#[test]
fn a_redirect_is_checked_like_the_first_url() {
    let server = serve_script(vec![(
        "HTTP/1.1 302 Found\r\nlocation: http://10.0.0.1/a.png",
        JSON,
        "",
    )]);
    let url = server.base_url.clone();
    let local = Guard {
        https_only: false,
        allow_loopback: true,
    };
    let error = hoocode_runtime::block_on_entry(download(&url, local, DOWNLOAD)).unwrap_err();
    assert_eq!(
        error,
        "image download failed: the URL points to a private address"
    );
    assert_eq!(server.requests().len(), 1);
}
