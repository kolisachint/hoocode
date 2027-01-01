use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoocode_ai_types::Content;
use hoocode_code_tool_api::{ToolDefinition, ToolOrigin};
use hoocode_code_tool_web::{
    create_web_tool_definitions, GatedTransport, SearchConfig, WebGate, WebToolOptions, WEB_FETCH,
    WEB_SEARCH,
};
use serde_json::{json, Value};
use webfetch_core::transport::{HttpRequest, Method, Transport, TransportError};

/// Records what it is asked and refuses URLs that hold `refuse`.
#[derive(Default)]
struct Gate {
    asked: Mutex<Vec<String>>,
    refuse: Option<String>,
    slow: bool,
}

impl WebGate for Gate {
    fn check(&self, url: &str) -> Result<(), String> {
        let mut asked = self.asked.lock().unwrap();
        asked.push(url.to_owned());
        if self.slow && asked.len() == 1 {
            std::thread::sleep(Duration::from_millis(1100));
        }
        match &self.refuse {
            Some(part) if url.contains(part) => Err("the user said no".to_owned()),
            _ => Ok(()),
        }
    }
}

/// Serves `respond(path)` as raw HTTP responses. Returns `http://127.0.0.1:<port>`.
fn serve(respond: impl Fn(&str) -> Vec<u8> + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buffer) {
                    Ok(n) if n > 0 => request.extend_from_slice(&buffer[..n]),
                    _ => break,
                }
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let path = text.split(' ').nth(1).unwrap_or("/").to_owned();
            let _ = stream.write_all(&respond(&path));
        }
    });
    base
}

fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn html(body: &str) -> Vec<u8> {
    response("200 OK", "content-type: text/html\r\n", body.as_bytes())
}

fn tools(gate: &Arc<Gate>, allow_loopback: bool, search: &[(&str, &str)]) -> Vec<ToolDefinition> {
    let gate = gate.clone();
    let values = search
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let config = SearchConfig::new(values);
    create_web_tool_definitions(WebToolOptions {
        gate: Arc::new(move |_| gate.clone()),
        search: Arc::new(move || config.clone()),
        allow_loopback,
    })
}

/// Runs a call the way the agent does: preflight, then execute.
fn call(tools: &[ToolDefinition], name: &str, args: Value) -> Result<(String, Value), String> {
    let tool = tools.iter().find(|t| t.name == name).unwrap();
    let args = (tool.preflight.as_ref().unwrap())(args, None)?;
    let result = (tool.execute)("call".to_owned(), args, None, None, None)
        .map_err(|e| format!("execute: {e}"))?;
    match result.content.as_slice() {
        [Content::Text(text)] => Ok((text.text.clone(), result.details)),
        other => panic!("one text block, got {other:?}"),
    }
}

#[test]
fn both_tools_are_built_in() {
    let tools = tools(&Arc::default(), false, &[]);
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, [WEB_FETCH, WEB_SEARCH]);
    assert!(tools.iter().all(|t| t.origin == ToolOrigin::BuiltIn));
}

#[test]
fn a_page_comes_back_as_text_with_its_links() {
    let base = serve(|_| {
        html("<title>Owls</title><h1>Owls</h1><p>Owls hunt at night. See <a href=\"/more\">more</a>.</p>")
    });
    let gate = Arc::<Gate>::default();
    let (text, details) = call(
        &tools(&gate, true, &[]),
        WEB_FETCH,
        json!({"url": format!("{base}/owls")}),
    )
    .unwrap();
    assert!(text.starts_with(&format!("Owls\n{base}/owls\n")), "{text}");
    assert!(text.contains("Owls hunt at night."), "{text}");
    assert!(text.contains(&format!("{base}/more")), "{text}");
    assert_eq!(details["truncated"], false);
    assert_eq!(*gate.asked.lock().unwrap(), [format!("{base}/owls")]);
}

#[test]
fn a_long_page_says_where_to_read_on() {
    let body = format!("<p>{}</p><p>THE END</p>", "word ".repeat(4000));
    let base = serve(move |_| html(&body));
    let tools = tools(&Arc::default(), true, &[]);
    let (text, details) = call(&tools, WEB_FETCH, json!({"url": base, "max_tokens": 50})).unwrap();
    assert_eq!(details["truncated"], true);
    let offset: usize = text
        .rsplit_once("offset ")
        .unwrap()
        .1
        .trim_end_matches(".]")
        .parse()
        .unwrap();
    assert!(!text.contains("THE END"));
    let (rest, _) = call(
        &tools,
        WEB_FETCH,
        json!({"url": base, "offset": offset, "max_tokens": 20000}),
    )
    .unwrap();
    assert!(rest.contains("THE END"));
}

#[test]
fn a_gzip_body_is_decoded() {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(b"squeezed text").unwrap();
    let body = encoder.finish().unwrap();
    let base = serve(move |_| {
        response(
            "200 OK",
            "content-type: text/plain\r\ncontent-encoding: gzip\r\n",
            &body,
        )
    });
    let (text, _) = call(
        &tools(&Arc::default(), true, &[]),
        WEB_FETCH,
        json!({"url": base}),
    )
    .unwrap();
    assert!(text.contains("squeezed text"), "{text}");
}

/// A private address is refused before the user is asked.
#[test]
fn a_private_address_is_refused_without_asking() {
    let gate = Arc::<Gate>::default();
    let tools = tools(&gate, false, &[]);
    for url in [
        "http://127.0.0.1:1/",
        "http://10.1.2.3/",
        "http://169.254.169.254/",
    ] {
        let error = call(&tools, WEB_FETCH, json!({"url": url})).unwrap_err();
        assert!(!error.starts_with("execute"), "{url}: {error}");
    }
    assert!(gate.asked.lock().unwrap().is_empty());
}

/// A public page may not lead the call to a private address, or to an origin the user refuses.
#[test]
fn every_redirect_is_checked_again() {
    let base = serve(|path| match path {
        "/private" => response("302 Found", "location: http://10.0.0.1/admin\r\n", b""),
        _ => response("302 Found", "location: http://refused.example/\r\n", b""),
    });
    let gate = Arc::new(Gate {
        refuse: Some("refused.example".to_owned()),
        ..Gate::default()
    });
    let tools = tools(&gate, true, &[]);
    let error = call(&tools, WEB_FETCH, json!({"url": format!("{base}/private")})).unwrap_err();
    assert!(error.contains("10.0.0.1 is private"), "{error}");
    let error = call(&tools, WEB_FETCH, json!({"url": format!("{base}/other")})).unwrap_err();
    assert!(error.contains("the user said no"), "{error}");
    let asked = gate.asked.lock().unwrap();
    assert!(!asked.iter().any(|u| u.contains("10.0.0.1")), "{asked:?}");
}

/// A name that resolves to a private address is refused, and only after the user allowed it.
#[test]
fn a_name_that_resolves_to_a_private_address_is_refused() {
    let gate = Arc::<Gate>::default();
    let transport = GatedTransport::new(gate.clone(), false, Duration::from_secs(5)).with_resolver(
        Arc::new(|_: &str, port| Ok(vec![([192, 168, 0, 7], port).into()])),
    );
    let error = hoocode_runtime::io_handle()
        .block_on(transport.send(HttpRequest {
            method: Method::Get,
            url: "https://intranet.example/".to_owned(),
            headers: Vec::new(),
            body: None,
            timeout: None,
        }))
        .unwrap_err();
    assert!(
        matches!(&error, TransportError::Other(m) if m.contains("192.168.0.7 (private)")),
        "{error:?}"
    );
    assert_eq!(gate.asked.lock().unwrap().len(), 1);
}

/// A search goes to the configured server with the key, and its hits come back with URLs.
#[test]
fn a_search_returns_titles_and_urls() {
    let base = serve(|path| {
        assert!(path.starts_with("/search?"), "{path}");
        let body = json!({"results": [
            {"title": "Barn owl", "content": "A pale owl.", "url": "https://owls.example/barn"},
        ]});
        response(
            "200 OK",
            "content-type: application/json\r\n",
            body.to_string().as_bytes(),
        )
    });
    let config = [("searchProvider", "searxng"), ("searxngUrl", base.as_str())];
    let gate = Arc::new(Gate {
        slow: true,
        ..Gate::default()
    });
    let (text, details) = call(
        &tools(&gate, true, &config),
        WEB_SEARCH,
        json!({"query": "owl"}),
    )
    .unwrap();
    assert!(text.contains("Barn owl"), "{text}");
    assert!(text.contains("https://owls.example/barn"), "{text}");
    assert_eq!(details["provider"], "searxng");
    assert_eq!(details["resultCount"], 1);
}

/// A refused search names the reason, and the fallback provider is asked about on its own.
#[test]
fn a_refused_search_says_why() {
    let gate = Arc::new(Gate {
        refuse: Some("127.0.0.1".to_owned()),
        ..Gate::default()
    });
    let config = [
        ("searchProvider", "searxng"),
        ("searxngUrl", "http://127.0.0.1:9"),
    ];
    let error = call(
        &tools(&gate, true, &config),
        WEB_SEARCH,
        json!({"query": "owl"}),
    )
    .unwrap_err();
    assert!(error.contains("the user said no"), "{error}");
}
