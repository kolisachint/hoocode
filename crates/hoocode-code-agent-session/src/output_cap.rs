//! The size limit on what a plugin, browser or MCP tool puts in the conversation.
//!
//! Built-in tools keep the `toolOutput` limits themselves and page past them. A tool from outside
//! knows no such limit, so the session holds its result to the same one: the model gets the
//! start, and the whole text is in a file it can search or read in parts.

use std::io::Write as _;
use std::sync::Arc;

use hoocode_agent_types::{AgentToolResult, ToolOrigin};
use hoocode_ai_types::Content;
use hoocode_code_tool_api::{format_size, truncate_head, ToolDefinition, TruncationOptions};
use hoocode_code_tool_bash::create_temp_log;

/// Gives `definition` the limits when it comes from a plugin or an MCP server. `limits` is read
/// for each call, so a changed setting applies at once.
pub(crate) fn capped(
    mut definition: ToolDefinition,
    limits: Arc<dyn Fn() -> TruncationOptions + Send + Sync>,
) -> ToolDefinition {
    if !matches!(
        definition.origin,
        ToolOrigin::Plugin { .. } | ToolOrigin::Mcp { .. }
    ) {
        return definition;
    }
    let execute = definition.execute;
    definition.execute = Arc::new(move |id, params, signal, on_update, ctx| {
        match execute(id, params, signal, on_update, ctx) {
            Ok(result) => Ok(cap_result(result, limits())),
            Err(error) => Err(match cap_text(&error.to_string(), limits()) {
                Some(short) => short.into(),
                None => error,
            }),
        }
    });
    definition
}

/// `result` with its text held to `limits` in all. Images pass.
fn cap_result(mut result: AgentToolResult, limits: TruncationOptions) -> AgentToolResult {
    let texts: Vec<&str> = result
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect();
    let Some(short) = cap_text(&texts.join("\n"), limits) else {
        return result;
    };
    let mut content = vec![Content::text(short)];
    content.extend(
        result
            .content
            .into_iter()
            .filter(|block| !matches!(block, Content::Text(_))),
    );
    result.content = content;
    result
}

/// The start of `text` with a line on what was left out, or `None` when it fits.
fn cap_text(text: &str, limits: TruncationOptions) -> Option<String> {
    let cut = truncate_head(text, limits);
    if !cut.truncated {
        return None;
    }
    let (kept, shown) = if cut.first_line_exceeds_limit {
        let end = text.floor_char_boundary(cut.max_bytes);
        let size = format_size(text.len());
        (
            &text[..end],
            format!("Showing the first {} of {size}", format_size(end)),
        )
    } else {
        (
            cut.content.as_str(),
            format!(
                "Showing lines 1-{} of {}",
                cut.output_lines, cut.total_lines
            ),
        )
    };
    let full = match save(text) {
        Some(path) => format!(". Full output: {path}. Search it or read a part of it"),
        None => String::new(),
    };
    Some(format!("{kept}\n\n[{shown}{full}.]"))
}

fn save(text: &str) -> Option<String> {
    let (path, mut file) = create_temp_log("hoocode-tool").ok()?;
    file.write_all(text.as_bytes()).ok()?;
    Some(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(lines: usize, bytes: usize) -> TruncationOptions {
        TruncationOptions {
            max_lines: Some(lines),
            max_bytes: Some(bytes),
        }
    }

    fn saved(note: &str) -> String {
        let path = note
            .split("Full output: ")
            .nth(1)
            .and_then(|rest| rest.split(". Search").next())
            .expect("a path");
        let text = std::fs::read_to_string(path).expect("the full text");
        std::fs::remove_file(path).expect("remove");
        text
    }

    #[test]
    fn a_long_result_keeps_its_start_and_saves_the_rest() {
        assert_eq!(cap_text("a\nb", limits(2, 100)), None);
        let text = "one\ntwo\nthree";
        let short = cap_text(text, limits(2, 100)).expect("cut");
        assert!(
            short.starts_with("one\ntwo\n\n[Showing lines 1-2 of 3. "),
            "{short}"
        );
        assert_eq!(saved(&short), text);
    }

    #[test]
    fn one_very_long_line_is_cut_at_a_character() {
        let text = "é".repeat(100);
        let short = cap_text(&text, limits(10, 51)).expect("cut");
        assert!(short.starts_with(&"é".repeat(25)), "{short}");
        assert!(
            short.contains("[Showing the first 50B of 200B. "),
            "{short}"
        );
        assert_eq!(saved(&short), text);
    }

    #[test]
    fn images_pass_and_texts_share_the_limit() {
        let image = Content::Image(hoocode_ai_types::ImageContent {
            data: "AA==".to_owned(),
            media_type: "image/png".to_owned(),
        });
        let result = AgentToolResult {
            content: vec![Content::text("a\nb"), image.clone(), Content::text("c\nd")],
            details: serde_json::Value::Null,
            terminate: false,
        };
        let capped = cap_result(result, limits(3, 100));
        assert_eq!(capped.content.len(), 2);
        assert_eq!(capped.content[1], image);
        let Content::Text(text) = &capped.content[0] else {
            panic!("text first");
        };
        assert!(text.text.starts_with("a\nb\nc\n\n[Showing lines 1-3 of 4."));
        saved(&text.text);
    }
}
