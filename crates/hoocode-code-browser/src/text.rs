//! What the model reads back from a browser call: short plain text, never agent-browser's JSON.
//! agent-browser wraps each answer in bookkeeping (about 1,400 characters, the proxy address
//! included) that says nothing about the page.

use serde_json::Value;

/// The result of every tool but `BrowserScreenshot` and `BrowserTabs`, from agent-browser's
/// `data`.
pub fn result(tool: &str, args: &Value, data: &Value) -> String {
    let field = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or_default();
    match tool {
        "BrowserOpen" => match field("title") {
            "" => format!("Opened {}", field("url")),
            title => format!("Opened {}\n{title}", field("url")),
        },
        "BrowserSnapshot" => match field("snapshot").trim_end() {
            "" => format!(
                "{}\n\n[The page shows no text. It may still be loading: use BrowserWait, or look at it with BrowserScreenshot.]",
                field("origin")
            ),
            snapshot => format!("{}\n\n{snapshot}", field("origin")),
        },
        "BrowserAct" => acted(args, data),
        "BrowserWait" => "The wait is over: what you waited for is there.".to_owned(),
        "BrowserNav" => format!("The tab is now at {}", field("url")),
        "BrowserEval" => match data.get("result") {
            None | Some(Value::Null) => "null".to_owned(),
            Some(Value::String(text)) => text.clone(),
            Some(value) => serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
        },
        _ => data.to_string(),
    }
}

/// `BrowserWait` with only a time has nothing to find.
pub fn waited_for_time(args: &Value) -> bool {
    !["text", "ref", "load"].iter().any(|key| {
        args.get(key)
            .and_then(Value::as_str)
            .is_some_and(|v| !v.is_empty())
    })
}

/// Whether a `BrowserAct` call can take the tab to another page: a click, or a key that presses
/// what has the focus.
pub fn may_leave_page(args: &Value) -> bool {
    let arg = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or_default();
    match arg("action") {
        "click" => true,
        "press" => matches!(arg("value"), "Enter" | "NumpadEnter" | " " | "Space"),
        _ => false,
    }
}

fn acted(args: &Value, data: &Value) -> String {
    let arg = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or_default();
    let (reference, value) = (arg("ref"), arg("value"));
    let mut text = match arg("action") {
        "click" => format!("Clicked {reference}."),
        "fill" => format!("Filled {reference}."),
        "select" => format!("Selected {value:?} in {reference}."),
        "check" => format!("Checked {reference}."),
        "uncheck" => format!("Unchecked {reference}."),
        "hover" => format!("The pointer is over {reference}."),
        _ => format!(
            "Pressed {}.",
            if value.is_empty() { reference } else { value }
        ),
    };
    if data.get("dialogOpened") == Some(&Value::Bool(true)) {
        text.push_str(" The page showed a message box, which was closed.");
    }
    text
}

/// One tab of `BrowserTabs list`: its number, page and anything it opened.
pub fn tab_lines(number: usize, tabs: &[Value]) -> String {
    let page = |tab: &Value| {
        let field = |name: &str| tab.get(name).and_then(Value::as_str).unwrap_or_default();
        match (field("title"), field("url")) {
            ("", url) => url.to_owned(),
            (title, url) if url.ends_with(title) => url.to_owned(),
            (title, url) => format!("{title} - {url}"),
        }
    };
    let active = tabs
        .iter()
        .position(|tab| tab.get("active") == Some(&Value::Bool(true)))
        .unwrap_or(0);
    let mut text = match tabs.get(active) {
        Some(tab) => format!("tab {number}: {}", page(tab)),
        None => format!("tab {number}: no page"),
    };
    for (index, tab) in tabs.iter().enumerate() {
        if index != active {
            text.push_str(&format!(
                "\n  it opened: {} (to use that page, give its address to BrowserOpen)",
                page(tab)
            ));
        }
    }
    text
}

/// agent-browser's reason for a failed call, with the next step where there is one.
pub fn error(tool: &str, args: &Value, message: &str) -> String {
    let url = args.get("url").and_then(Value::as_str).unwrap_or_default();
    if let Some(reason) = message.strip_prefix("Navigation failed: ") {
        return format!("Could not open {url}: {reason}");
    }
    if message.starts_with("Unknown ref") {
        return format!("{message}. Refs change with the page: take a new BrowserSnapshot and use a ref from it.");
    }
    if let Some(limit) = message.strip_prefix("Wait timed out after ") {
        let arg = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or_default();
        let awaited = match (arg("text"), arg("ref")) {
            ("", "") => "The page did not finish loading".to_owned(),
            ("", reference) => format!("{reference} did not appear"),
            (text, _) => format!("The page did not show {text:?} (upper and lower case count)"),
        };
        let seconds = limit
            .strip_suffix("ms")
            .and_then(|ms| ms.parse::<u64>().ok())
            .map_or_else(|| limit.to_owned(), |ms| format!("{} s", ms.div_ceil(1000)));
        return format!("{awaited} within {seconds}. BrowserSnapshot tells what is there now.");
    }
    if browser_gone(message) {
        return format!(
            "The browser closed, and its tabs with it. {}",
            if tool == "BrowserOpen" {
                "Try again: it starts a new one."
            } else {
                "Open the page again with BrowserOpen."
            }
        );
    }
    message.to_owned()
}

/// Whether the failure is Chrome itself being gone.
fn browser_gone(message: &str) -> bool {
    message.contains("CDP connection failed")
        || message.contains("CDP response channel closed")
        || message.contains("Failed to connect to CDP")
}

/// Why Chrome did not start, from what it wrote: its last line that is not about the desktop bus,
/// without the `[pid:tid:date:ERROR:file(line)]` in front.
pub fn chrome_reason(lines: &[String]) -> Option<String> {
    lines
        .iter()
        .rev()
        .map(|line| match line.split_once("] ") {
            Some((head, rest)) if head.starts_with('[') => rest.trim(),
            _ => line.trim(),
        })
        .find(|line| !line.is_empty() && !line.contains("the bus"))
        .map(|line| line.chars().take(300).collect())
}

/// The address `BrowserOpen` may open: a web page or a local file. Chrome's own pages
/// (`chrome://`) can close the browser, and `javascript:` and `data:` are not addresses.
pub fn check_url(url: &str) -> Result<(), String> {
    let scheme = url.split_once(':').and_then(|(scheme, rest)| {
        let port = rest.starts_with(|c: char| c.is_ascii_digit());
        let plain = scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-'));
        (plain && !port).then(|| scheme.to_ascii_lowercase())
    });
    match scheme.as_deref() {
        None | Some("http" | "https" | "file") => Ok(()),
        Some("about") if url.eq_ignore_ascii_case("about:blank") => Ok(()),
        Some(scheme) => Err(format!(
            "BrowserOpen opens web pages and local files (http, https, file), not {scheme}: addresses."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The bookkeeping agent-browser sends with every answer.
    fn noisy(mut data: Value) -> Value {
        data["lifecycle"] =
            json!({"settings": {"changes": [{"requested": "http://user:pw@proxy:1"}]}});
        data
    }

    #[test]
    fn a_click_or_enter_may_open_a_page_and_typing_does_not() {
        assert!(may_leave_page(&json!({"action": "click", "ref": "e1"})));
        assert!(may_leave_page(
            &json!({"action": "press", "value": "Enter"})
        ));
        assert!(!may_leave_page(&json!({"action": "press", "value": "a"})));
        assert!(!may_leave_page(
            &json!({"action": "fill", "ref": "e1", "value": "Enter"})
        ));
    }

    #[test]
    fn results_are_plain_text_without_bookkeeping() {
        let cases = [
            (
                "BrowserOpen",
                json!({"url": "http://a/"}),
                json!({"title": "Order", "url": "http://a/", "targetId": "X"}),
                "Opened http://a/\nOrder",
            ),
            (
                "BrowserSnapshot",
                json!({}),
                json!({"origin": "http://a/", "snapshot": "- link \"B\" [ref=e1]", "refs": {"e1": {}}}),
                "http://a/\n\n- link \"B\" [ref=e1]",
            ),
            (
                "BrowserAct",
                json!({"action": "click", "ref": "e4"}),
                json!({"clicked": "e4", "dialogOpened": true}),
                "Clicked e4. The page showed a message box, which was closed.",
            ),
            (
                "BrowserAct",
                json!({"action": "press", "value": "Enter"}),
                json!({"pressed": "Enter"}),
                "Pressed Enter.",
            ),
            (
                "BrowserNav",
                json!({"action": "back"}),
                json!({"url": "http://a/"}),
                "The tab is now at http://a/",
            ),
            (
                "BrowserEval",
                json!({"js": "document.title"}),
                json!({"result": "Order"}),
                "Order",
            ),
            (
                "BrowserEval",
                json!({"js": "1"}),
                json!({"result": [1]}),
                "[\n  1\n]",
            ),
        ];
        for (tool, args, data, wanted) in cases {
            assert_eq!(result(tool, &args, &noisy(data)), wanted, "{tool}");
        }
        assert!(result(
            "BrowserSnapshot",
            &json!({}),
            &json!({"origin": "http://a/"})
        )
        .contains("BrowserWait"));
    }

    #[test]
    fn a_tab_names_its_page_and_what_it_opened() {
        let tabs = [
            json!({"active": true, "title": "Order", "url": "http://a/form"}),
            json!({"active": false, "title": "a/other", "url": "http://a/other"}),
        ];
        assert_eq!(
            tab_lines(2, &tabs),
            "tab 2: Order - http://a/form\n  it opened: http://a/other (to use that page, give its address to BrowserOpen)"
        );
    }

    #[test]
    fn errors_say_what_to_do_next() {
        let open = json!({"url": "http://nope.invalid/"});
        assert_eq!(
            error(
                "BrowserOpen",
                &open,
                "Navigation failed: net::ERR_NAME_NOT_RESOLVED"
            ),
            "Could not open http://nope.invalid/: net::ERR_NAME_NOT_RESOLVED"
        );
        assert!(error("BrowserAct", &json!({}), "Unknown ref: e9").contains("new BrowserSnapshot"));
        assert!(error(
            "BrowserSnapshot",
            &json!({}),
            "CDP connection failed: refused"
        )
        .contains("with BrowserOpen"));
        let waited = |args| error("BrowserWait", &args, "Wait timed out after 25000ms");
        assert_eq!(
            waited(json!({"text": "Saved"})),
            "The page did not show \"Saved\" (upper and lower case count) within 25 s. BrowserSnapshot tells what is there now."
        );
        assert!(waited(json!({"load": "networkidle"})).starts_with("The page did not finish"));
    }

    #[test]
    fn chrome_says_why_it_stopped() {
        let lines = [
            "[1:2:0102/09.1:ERROR:bus.cc(407)] Failed to connect to the bus: no address".to_owned(),
            "[1:1:0102/09.1:ERROR:zygote.cc(1)] Running as root without --no-sandbox is not supported.".to_owned(),
            "[1:2:0102/09.1:ERROR:bus.cc(407)] Failed to connect to the bus: no address".to_owned(),
            String::new(),
        ];
        assert_eq!(
            chrome_reason(&lines).unwrap(),
            "Running as root without --no-sandbox is not supported."
        );
        assert_eq!(chrome_reason(&[]), None);
    }

    #[test]
    fn only_pages_and_files_open() {
        for url in [
            "http://a/",
            "https://a/",
            "file:///a",
            "localhost:3000",
            "a.b/c:d",
            "about:blank",
        ] {
            assert!(check_url(url).is_ok(), "{url}");
        }
        for url in [
            "chrome://settings",
            "javascript:alert(1)",
            "data:text/html,x",
            "view-source:http://a/",
            "about:crash",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
    }
}
