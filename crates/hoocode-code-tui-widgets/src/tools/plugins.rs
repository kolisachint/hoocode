//! `core/tools/plugins.ts` renderers: the plugin tools' results (count line,
//! then rows, peek-trimmed).

use std::rc::Rc;

use hoocode_code_tui_theme::theme;
use hoocode_tui_components::markdown::js_trim;

use super::text;
use crate::fold::peek_block;
use crate::tool_execution::{ToolRenderDefinition, ToolResultView};

/// The plugin tools that render their own result. This must match the real
/// tool names in `hoocode-code-permissions` `PLUGIN_TOOLS`; this crate does not
/// depend on that crate, so a test in `hoocode-code-tui-app` asserts the match.
pub const RENDERED_PLUGIN_TOOLS: [&str; 5] = [
    "SearchPlugins",
    "ListPlugins",
    "InstallPlugin",
    "UninstallPlugin",
    "ProposePlugin",
];

pub fn format_plugin_tool_result(result: &ToolResultView<'_>, expanded: bool) -> String {
    let t = theme();
    let text = result.text(false);
    let output = js_trim(&text);
    if output.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = output.split('\n').map(str::to_string).collect();
    // The first row (the count line) is muted, the rows under it are body text.
    peek_block(expanded, &lines, |shown| {
        shown
            .iter()
            .enumerate()
            .map(|(i, line)| {
                if i == 0 {
                    t.fg("muted", line)
                } else {
                    t.fg("toolOutput", line)
                }
            })
            .collect()
    })
}

pub fn definition() -> ToolRenderDefinition {
    ToolRenderDefinition {
        render_call: None,
        render_result: Some(Rc::new(|result, _, ctx| {
            Ok(text(format_plugin_tool_result(result, ctx.expanded)))
        })),
    }
}
