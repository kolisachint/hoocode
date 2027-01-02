//! The arguments of both tools: their schemas, and the checks that need no request.

use hoocode_ai_util::net::{check_literal, Target};
use serde::Deserialize;
use serde_json::{json, Value};
use webfetch::types::{ContentType, FetchOptions};
use websearch::types::SearchOptions;

/// Output cap of `WebFetch` when the model gives none.
const DEFAULT_MAX_TOKENS: usize = 6_000;
/// Per-request timeout caps, in seconds. A fetch is at most three attempts at one request, so
/// `3 x cap` stays inside the call's budget.
pub(crate) const FETCH_TIMEOUT_CAP_SECS: u64 = 8;
pub(crate) const SEARCH_TIMEOUT_CAP_SECS: u64 = 12;

/// Why an address on this machine or its network is refused.
pub(crate) const PUBLIC_ONLY: &str =
    "The web tools open public addresses only, not this machine or its network.";

#[derive(Deserialize)]
pub(crate) struct FetchArgs {
    pub(crate) url: String,
    output: Option<String>,
    max_tokens: Option<usize>,
    offset: Option<usize>,
    outline: Option<bool>,
    grep: Option<String>,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct SearchArgs {
    query: String,
    max_results: Option<usize>,
    safe_search: Option<String>,
    timeout: Option<u64>,
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(args: &Value) -> Result<T, String> {
    T::deserialize(args).map_err(|e| format!("invalid arguments: {e}"))
}

pub(crate) fn fetch_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "url": {"type": "string", "description": "The http or https URL to read"},
            "output": {"type": "string", "enum": ["text", "markdown", "structured"], "description": "Output format (default text)"},
            "max_tokens": {"type": "integer", "minimum": 1, "description": "Cap on the output in tokens (default 6000)"},
            "offset": {"type": "integer", "minimum": 0, "description": "Where to start in the page's text, to read on from a cut page. Use the offset the last call gave."},
            "outline": {"type": "boolean", "description": "Return only the headings and the offset of each section. Read this first on a long page."},
            "grep": {"type": "string", "description": "Return only where the page matches this regular expression, with the text around it"},
            "timeout": {"type": "integer", "minimum": 1, "description": "Seconds per request (at most 8)"}
        },
        "required": ["url"]
    })
}

pub(crate) fn search_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {"type": "string", "minLength": 1, "description": "What to search for"},
            "max_results": {"type": "integer", "minimum": 1, "description": "Most results to return (default 5)"},
            "safe_search": {"type": "string", "enum": ["on", "off"], "description": "Safe search"},
            "timeout": {"type": "integer", "minimum": 1, "description": "Seconds per request (at most 12)"}
        },
        "required": ["query"]
    })
}

impl FetchArgs {
    /// The arguments as options, checked before any request: a bad argument costs no download.
    pub(crate) fn options(&self) -> Result<FetchOptions, String> {
        let content_type = match self.output.as_deref() {
            None => ContentType::Text,
            Some(s @ ("text" | "markdown" | "structured")) => ContentType::parse(s),
            Some(other) => {
                return Err(format!(
                    "output must be text, markdown or structured, not `{other}`"
                ))
            }
        };
        let options = FetchOptions {
            url: self.url.clone(),
            content_type,
            max_tokens: Some(self.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)),
            offset: self.offset.unwrap_or(0),
            outline: self.outline.unwrap_or(false),
            grep: self.grep.clone(),
            timeout_secs: self
                .timeout
                .unwrap_or(FETCH_TIMEOUT_CAP_SECS)
                .clamp(1, FETCH_TIMEOUT_CAP_SECS),
        };
        options.validate().map_err(|e| e.to_string())?;
        Ok(options)
    }
}

impl SearchArgs {
    /// The arguments as options, without a provider.
    pub(crate) fn options(&self) -> Result<SearchOptions, String> {
        let safe_search = match self.safe_search.as_deref() {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(other) => return Err(format!("safe_search must be on or off, not `{other}`")),
        };
        let options = SearchOptions {
            query: self.query.clone(),
            max_results: Some(self.max_results.unwrap_or(5)),
            safe_search,
            timeout_secs: self
                .timeout
                .unwrap_or(SEARCH_TIMEOUT_CAP_SECS)
                .clamp(1, SEARCH_TIMEOUT_CAP_SECS),
            ..Default::default()
        };
        options.validate().map_err(|e| e.to_string())?;
        Ok(options)
    }
}

/// `url` with `https://` in front when it only names a host, as people write one
/// (`example.com/docs`). The permission question and the transcript then show what is opened.
pub(crate) fn whole_url(url: &str) -> Option<String> {
    let host = url.split(['/', '?', '#']).next().unwrap_or_default();
    // `example.com:8080` parses with `example.com` as its scheme.
    let named = host.contains('.')
        && !host.starts_with('.')
        && host
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | ':'));
    (named && !url.contains("://")).then(|| format!("https://{url}"))
}

/// The host and port of `url`, when it is http or https and its host is not a literal address
/// the SSRF block refuses. Nothing is resolved here.
pub(crate) fn check_url(url: &str, allow_loopback: bool) -> Result<(reqwest::Url, Target), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| {
        format!("{url:?} is not a web address. Give the whole address, with https:// in front.")
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "WebFetch reads http and https addresses only, not {}:. Use Read for a file.",
            parsed.scheme()
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| format!("{url:?} has no host"))?;
    let target = Target {
        host: host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
        port: parsed.port_or_known_default().unwrap_or(80),
    };
    check_literal(&target, allow_loopback).map_err(|reason| format!("{reason}. {PUBLIC_ONLY}"))?;
    Ok((parsed, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(args: Value) -> Result<FetchOptions, String> {
        parse::<FetchArgs>(&args).and_then(|a| a.options())
    }

    fn search(args: Value) -> Result<SearchOptions, String> {
        parse::<SearchArgs>(&args).and_then(|a| a.options())
    }

    #[test]
    fn bad_fetch_arguments_fail_before_any_request() {
        let url = "https://x.test/";
        assert!(fetch(json!({})).is_err());
        assert!(fetch(json!({"url": url, "max_tokens": 0})).is_err());
        assert!(fetch(json!({"url": url, "output": "pdf"})).is_err());
        let error = fetch(json!({"url": url, "grep": "([a-"})).unwrap_err();
        assert!(error.contains("([a-"), "{error}");
    }

    #[test]
    fn timeouts_are_capped() {
        let options = fetch(json!({"url": "https://x.test/", "timeout": 99})).unwrap();
        assert_eq!(options.timeout_secs, FETCH_TIMEOUT_CAP_SECS);
        let options = search(json!({"query": "x", "timeout": 60})).unwrap();
        assert_eq!(options.timeout_secs, SEARCH_TIMEOUT_CAP_SECS);
    }

    #[test]
    fn a_blank_query_is_refused() {
        assert!(search(json!({"query": "  \t"})).is_err());
        assert!(search(json!({"query": "x", "safe_search": "maybe"})).is_err());
    }

    #[test]
    fn a_bare_host_gets_https() {
        for (given, whole) in [
            ("example.com", Some("https://example.com")),
            ("docs.rs/tokio?x=1", Some("https://docs.rs/tokio?x=1")),
            ("example.com:8080/a", Some("https://example.com:8080/a")),
            ("https://example.com", None),
            ("file:///etc/passwd", None),
            ("the page about owls", None),
            ("localhost:3000", None),
            ("", None),
        ] {
            assert_eq!(whole_url(given).as_deref(), whole, "{given}");
        }
    }

    /// Every spelling of a private address, and every other scheme, stops before the user is
    /// asked and before any lookup.
    #[test]
    fn private_addresses_and_other_schemes_are_refused() {
        for url in [
            "http://127.0.0.1/",
            "http://127.1/",
            "http://0x7f000001/",
            "http://2130706433/",
            "http://[::1]:8080/",
            "http://[::ffff:10.0.0.1]/",
            "http://10.0.0.5/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "file:///etc/passwd",
            "ftp://example.com/",
            "example.com",
        ] {
            assert!(check_url(url, false).is_err(), "{url}");
        }
        assert!(check_url("https://example.com/a", false).is_ok());
        assert!(check_url("http://127.0.0.1:9/", true).is_ok());
        assert!(check_url("http://10.0.0.5/", true).is_err());
    }
}
