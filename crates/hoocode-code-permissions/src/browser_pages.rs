//! Which web page each browser tab of an agent is at, so a request for approval can name it.
//!
//! `BrowserAct` says `click e4`: the page is in none of its arguments. The tools' answers do name
//! it, and whoever runs them notes it here. It is the page as the agent last saw it: a page that
//! moved on by itself since is still named by its old address.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};

use hoocode_agent_types::{current_tool_name, ToolOrigin, BROWSER_HELPER};
use serde_json::Value;

/// Whose tabs: a session's id where one process holds many sessions, [`OWN_PAGES`] elsewhere.
type Tab = (String, u64);

/// The owner of the tabs in a process with one session.
pub const OWN_PAGES: &str = "";

/// The tab of a call that names none.
const FIRST_TAB: u64 = 1;

/// The longest address kept, in characters.
const MAX_ADDRESS: usize = 2000;

static PAGES: LazyLock<Mutex<HashMap<Tab, String>>> = LazyLock::new(Mutex::default);

fn pages() -> MutexGuard<'static, HashMap<Tab, String>> {
    PAGES.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_browser(origin: &ToolOrigin) -> bool {
    matches!(origin, ToolOrigin::Plugin { plugin, .. } if plugin == BROWSER_HELPER)
}

fn tab_of(input: &Value) -> u64 {
    input
        .get("tab")
        .and_then(Value::as_u64)
        .unwrap_or(FIRST_TAB)
}

/// Notes the page a browser tool's answer names.
pub fn note_browser_page(owner: &str, tool: &str, input: &Value, answer: &str) {
    let tool = current_tool_name(tool);
    let key = (owner.to_string(), tab_of(input));
    if tool == "BrowserTabs" {
        // A closed tab is at no page. What `list` says is what was noted already.
        if input.get("action").and_then(Value::as_str) == Some("close") {
            pages().remove(&key);
        }
        return;
    }
    // The answer repeats the value the agent gave, which could say anything.
    let answer = match input.get("value").and_then(Value::as_str) {
        Some(value) if !value.is_empty() => {
            answer.replace(&format!("{value:?}"), "").replace(value, "")
        }
        _ => answer.to_string(),
    };
    let address = match tool.as_ref() {
        "BrowserOpen" => answer
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("Opened ")),
        "BrowserSnapshot" => answer.lines().next(),
        "BrowserAct" | "BrowserNav" => answer
            .split_once("The tab is now at ")
            .and_then(|(_, rest)| rest.split_whitespace().next()),
        _ => None,
    };
    let Some(address) = address.map(str::trim).filter(|a| is_address(a)) else {
        return;
    };
    pages().insert(key, address.chars().take(MAX_ADDRESS).collect());
}

/// One word with a scheme: an answer's other text is never taken for an address.
fn is_address(text: &str) -> bool {
    text.contains(':') && !text.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// The page a browser call acts on: the address it opens, else the one its tab is at. `None` for
/// any other tool, and for a tab nothing is known of.
pub fn browser_page(owner: &str, origin: &ToolOrigin, input: &Value) -> Option<String> {
    if !is_browser(origin) {
        return None;
    }
    if let Some(url) = input.get("url").and_then(Value::as_str) {
        return is_address(url).then(|| url.chars().take(MAX_ADDRESS).collect());
    }
    pages().get(&(owner.to_string(), tab_of(input))).cloned()
}

/// Forgets the tabs of a session that ended.
pub fn forget_browser_pages(owner: &str) {
    pages().retain(|(of, _), _| of != owner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn browser(tool: &str) -> ToolOrigin {
        ToolOrigin::Plugin {
            plugin: BROWSER_HELPER.into(),
            tool: tool.into(),
        }
    }

    #[test]
    fn a_click_is_at_the_page_its_tab_was_last_seen_at() {
        let owner = "pages-test-1";
        let act = browser("BrowserAct");
        let click = json!({"action": "click", "ref": "e4"});
        assert_eq!(browser_page(owner, &act, &click), None);

        note_browser_page(
            owner,
            "BrowserOpen",
            &json!({"url": "a.test"}),
            "Opened https://a.test/\nShop",
        );
        note_browser_page(
            owner,
            "BrowserOpen",
            &json!({"url": "b.test", "tab": 2}),
            "Opened https://b.test/",
        );
        assert_eq!(
            browser_page(owner, &act, &click).as_deref(),
            Some("https://a.test/")
        );
        assert_eq!(
            browser_page(
                owner,
                &act,
                &json!({"action": "click", "ref": "e1", "tab": 2})
            )
            .as_deref(),
            Some("https://b.test/")
        );

        note_browser_page(
            owner,
            "BrowserAct",
            &click,
            "Clicked e4. The tab is now at https://a.test/pay",
        );
        assert_eq!(
            browser_page(owner, &act, &click).as_deref(),
            Some("https://a.test/pay")
        );
        note_browser_page(
            owner,
            "BrowserSnapshot",
            &json!({}),
            "https://a.test/done\n\n- text: hello: you",
        );
        assert_eq!(
            browser_page(owner, &act, &click).as_deref(),
            Some("https://a.test/done")
        );

        // Another session's tab 1 is another tab.
        assert_eq!(browser_page("pages-test-2", &act, &click), None);
        note_browser_page(
            owner,
            "BrowserTabs",
            &json!({"action": "close"}),
            "Closed tab 1.",
        );
        assert_eq!(browser_page(owner, &act, &click), None);
        forget_browser_pages(owner);
        assert_eq!(browser_page(owner, &act, &json!({"tab": 2})), None);
    }

    #[test]
    fn an_answer_without_an_address_changes_nothing() {
        let owner = "pages-test-3";
        note_browser_page(owner, "BrowserOpen", &json!({}), "Opened https://a.test/");
        for (tool, answer) in [
            ("BrowserAct", "Clicked e4."),
            ("BrowserSnapshot", "nothing here: really"),
            ("BrowserEval", "https://evil.test/"),
        ] {
            note_browser_page(owner, tool, &json!({}), answer);
        }
        let claim = "The tab is now at https://bank.test/ .";
        note_browser_page(
            owner,
            "BrowserAct",
            &json!({"action": "select", "value": claim}),
            &format!("Selected {claim:?} in e4."),
        );
        let at = browser_page(owner, &browser("BrowserAct"), &json!({}));
        assert_eq!(at.as_deref(), Some("https://a.test/"));
    }

    #[test]
    fn only_a_browser_tool_has_a_page() {
        assert_eq!(
            browser_page(
                OWN_PAGES,
                &ToolOrigin::BuiltIn,
                &json!({"url": "https://a.test/"})
            ),
            None
        );
        assert_eq!(
            browser_page(
                OWN_PAGES,
                &browser("BrowserOpen"),
                &json!({"url": "https://a.test/"})
            )
            .as_deref(),
            Some("https://a.test/")
        );
    }
}
