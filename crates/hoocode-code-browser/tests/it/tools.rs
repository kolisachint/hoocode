//! The declared tools (`tools.json`), which the helper serves as they are.

use serde_json::Value;

#[test]
fn every_declared_tool_is_complete() {
    let tools: Vec<Value> = serde_json::from_str(hoocode_code_browser::TOOLS_JSON).unwrap();
    let hints: Vec<(&str, &str)> = tools
        .iter()
        .map(|t| {
            (
                t["name"].as_str().unwrap(),
                t["permission"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        hints,
        [
            ("BrowserOpen", "read"),
            ("BrowserSnapshot", "read"),
            ("BrowserAct", "act"),
            ("BrowserScreenshot", "read"),
            ("BrowserTabs", "act"),
            ("BrowserWait", "read"),
            ("BrowserNav", "act"),
            ("BrowserEval", "dangerous"),
        ]
    );
    for tool in &tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert!(!tool["description"].as_str().unwrap().is_empty(), "{tool}");
    }
}
