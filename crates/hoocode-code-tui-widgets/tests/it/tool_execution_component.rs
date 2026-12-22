//! Port of the pin's `test/tool-execution-component.test.ts`.
//!
//! Not here: "bash execute emits an initial empty partial update" tests the
//! bash tool itself (in `hoocode-code-tool-bash/tests/bash_tool.rs`).

use std::cell::RefCell;
use std::rc::Rc;

use crate::support::{lock, strip, strip_all};
use hoocode_ai_types::Content;
use hoocode_code_tui_widgets::fold::PEEK_LINES;
use hoocode_code_tui_widgets::tool_execution::{
    ToolExecutionComponent, ToolExecutionOptions, ToolRenderDefinition,
};
use hoocode_code_tui_widgets::tool_signal::ToolResult;
use hoocode_code_tui_widgets::tools;
use hoocode_tui_components::Text;
use hoocode_tui_render::{Component, ComponentHandle};
use hoocode_tui_util::visible_width;
use serde_json::{json, Value};

fn cwd() -> String {
    std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn text(s: impl Into<String>) -> ComponentHandle {
    Rc::new(RefCell::new(Text::new(s, 0, 0)))
}

fn call_renderer(
    s: &'static str,
) -> Option<hoocode_code_tui_widgets::tool_execution::RenderCallFn> {
    Some(Rc::new(move |_, _| Ok(text(s))))
}

fn result_renderer(
    s: &'static str,
) -> Option<hoocode_code_tui_widgets::tool_execution::RenderResultFn> {
    Some(Rc::new(move |_, _, _| Ok(text(s))))
}

/// `createBaseToolDefinition()`: a registered tool with no renderers.
fn base() -> ToolRenderDefinition {
    ToolRenderDefinition::default()
}

fn component(
    name: &str,
    id: &str,
    args: Value,
    definition: Option<ToolRenderDefinition>,
) -> ToolExecutionComponent {
    ToolExecutionComponent::new(
        name,
        id,
        args,
        ToolExecutionOptions::default(),
        definition,
        &cwd(),
    )
}

fn result(text: &str, is_error: bool) -> ToolResult {
    ToolResult {
        content: vec![Content::text(text)],
        details: json!({}),
        is_error,
    }
}

fn lines_of(c: &mut ToolExecutionComponent, width: u16) -> Vec<String> {
    c.render(width).iter().map(|l| strip(l)).collect()
}

mod parity {
    use super::*;

    #[test]
    fn renders_the_status_dot_inline_with_the_first_call_line_not_on_its_own_line() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer("$ npm run check"),
            ..base()
        };
        let mut c = component("custom_tool", "tool-dot", json!({}), Some(def));
        let lines = lines_of(&mut c, 120);
        let dot_line = lines.iter().find(|l| l.contains('●')).expect("dot line");
        assert!(dot_line.contains("$ npm run check"));
        assert!(!lines.iter().any(|l| l.trim() == "●"));
    }

    #[test]
    fn prefixes_the_dot_on_the_first_line_and_indents_wrapped_continuation_lines() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer(
                "$ cd /Users/example/very/long/path && npm run check 2>&1 | tail -6",
            ),
            ..base()
        };
        let mut c = component("custom_tool", "tool-dot-wrap", json!({}), Some(def));
        let lines = lines_of(&mut c, 30);
        let dot = lines.iter().position(|l| l.contains('●')).unwrap();
        assert!(lines[dot].contains("$ cd"));
        let continuation = &lines[dot + 1];
        assert!(continuation.starts_with("  "));
        assert!(!continuation.contains('●'));
    }

    #[test]
    fn stacks_custom_call_and_result_renderers_like_the_old_implementation() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer("custom call"),
            render_result: result_renderer("custom result"),
        };
        let mut c = component("custom_tool", "tool-1", json!({}), Some(def));
        assert!(strip_all(&c.render(120)).contains("custom call"));
        c.update_result(result("done", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("custom call"));
        assert!(rendered.contains("custom result"));
    }

    #[test]
    fn uses_built_in_rendering_for_built_in_overrides_without_custom_renderers() {
        let _g = lock();
        let mut c = component(
            "Edit",
            "tool-2",
            json!({"path": "README.md", "oldText": "before", "newText": "after"}),
            Some(base()),
        );
        c.update_result(
            ToolResult {
                content: vec![],
                details: json!({"diff": "+1 after", "firstChangedLine": 1}),
                is_error: false,
            },
            false,
        );
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("Edit"));
        assert!(rendered.contains("README.md"));
        assert!(!rendered.contains(":1"));
    }

    #[test]
    fn preserves_legacy_file_path_rendering_compatibility_for_built_in_tools() {
        let _g = lock();
        let mut c = component("Read", "tool-3", json!({"file_path": "README.md"}), None);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("Read"));
        assert!(rendered.contains("README.md"));
    }

    #[test]
    fn does_not_duplicate_built_in_headers_when_passed_the_active_built_in_definition() {
        let _g = lock();
        let mut c = component(
            "Read",
            "tool-4",
            json!({"path": "README.md"}),
            Some(tools::read::definition()),
        );
        c.update_result(result("hello", false), false);
        let rendered = strip_all(&c.render(120));
        let reads = rendered
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|w| *w == "Read")
            .count();
        assert_eq!(reads, 1, "{rendered}");
    }

    #[test]
    fn inherits_missing_built_in_result_renderer_slot_from_the_built_in_tool() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer("override call"),
            ..base()
        };
        let mut c = component("Read", "tool-4b", json!({"path": "notes.txt"}), Some(def));
        c.update_result(result("hello", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("override call"));
        assert!(rendered.contains("hello"));
    }

    #[test]
    fn inherits_missing_built_in_call_renderer_slot_from_the_built_in_tool() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_result: result_renderer("override result"),
            ..base()
        };
        let mut c = component("Read", "tool-4c", json!({"path": "README.md"}), Some(def));
        c.update_result(result("hello", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("Read"));
        assert!(rendered.contains("README.md"));
        assert!(rendered.contains("override result"));
    }

    #[test]
    fn uses_custom_renderers_for_built_in_overrides_that_reuse_built_in_definition_parameters() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer("override call"),
            render_result: result_renderer("override result"),
        };
        let mut c = component("Read", "tool-4d", json!({"path": "README.md"}), Some(def));
        c.update_result(result("hello", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("override call"));
        assert!(rendered.contains("override result"));
        assert!(!rendered.contains("read README.md"));
    }

    #[test]
    fn uses_custom_renderers_for_built_in_overrides_that_reuse_wrapped_built_in_tool_parameters() {
        // Parameters are not part of the rendering half; a definition that
        // only brings its own renderers is the same case.
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer("wrapped override call"),
            render_result: result_renderer("wrapped override result"),
        };
        let mut c = component("Read", "tool-4e", json!({"path": "README.md"}), Some(def));
        c.update_result(result("hello", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("wrapped override call"));
        assert!(rendered.contains("wrapped override result"));
    }

    #[test]
    fn shares_renderer_state_across_custom_call_and_result_slots() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: Some(Rc::new(|_, ctx| {
                let token = ctx
                    .state
                    .entry("token")
                    .or_insert_with(|| json!("shared-token"))
                    .as_str()
                    .unwrap()
                    .to_string();
                Ok(text(format!("custom call {token}")))
            })),
            render_result: Some(Rc::new(|_, _, ctx| {
                let token = ctx.state.get("token").and_then(Value::as_str).unwrap_or("");
                Ok(text(format!("custom result {token}")))
            })),
        };
        let mut c = component("custom_tool", "tool-5", json!({}), Some(def));
        c.update_result(result("done", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("custom call shared-token"));
        assert!(rendered.contains("custom result shared-token"));
    }

    #[test]
    fn exposes_args_in_render_result_context() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer("call"),
            render_result: Some(Rc::new(|_, _, ctx| {
                Ok(text(format!(
                    "arg:{}",
                    ctx.args.get("foo").and_then(Value::as_str).unwrap_or("")
                )))
            })),
        };
        let mut c = component("custom_tool", "tool-5b", json!({"foo": "bar"}), Some(def));
        c.update_result(result("done", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        assert!(strip_all(&c.render(120)).contains("arg:bar"));
    }

    #[test]
    fn falls_back_when_custom_renderers_are_absent() {
        let _g = lock();
        let mut c = component("custom_tool", "tool-6", json!({"foo": "bar"}), Some(base()));
        c.update_result(result("done", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("custom_tool"));
        assert!(rendered.contains("done"));
    }

    #[test]
    fn trims_trailing_blank_display_lines_from_write_previews() {
        let _g = lock();
        let mut c = component(
            "Write",
            "tool-7",
            json!({"path": "README.md", "content": "one\ntwo\n"}),
            Some(tools::write::definition()),
        );
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("one"));
        assert!(rendered.contains("two"));
        assert!(!rendered.contains("two\n\n"));
    }

    #[test]
    fn trims_trailing_blank_display_lines_from_read_results() {
        let _g = lock();
        let mut c = component(
            "Read",
            "tool-8",
            json!({"path": "notes.txt"}),
            Some(tools::read::definition()),
        );
        c.update_result(result("one\ntwo\n", false), false);
        // Single view: bodies open on the toggle.
        c.set_expanded(true);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("one"));
        assert!(rendered.contains("two"));
        assert!(!rendered.contains("two\n\n"));
    }

    struct Compact {
        title: &'static str,
        path: String,
        compact: String,
        absent: Option<&'static str>,
    }

    fn compact_scenarios() -> Vec<Compact> {
        let cwd = cwd();
        let outside =
            std::path::absolute(std::path::Path::new(&cwd).join("..").join("AGENTS.md")).unwrap();
        let outside = hoocode_code_paths::format_path_relative_to_cwd_or_absolute(
            &outside,
            std::path::Path::new(&cwd),
        );
        vec![
            Compact {
                title: "SKILL.md",
                path: format!("{cwd}/attio/SKILL.md"),
                compact: "[skill] attio".into(),
                absent: Some("read skill attio"),
            },
            Compact {
                title: "AGENTS.md",
                path: format!("{cwd}/.hoocode/AGENTS.md"),
                compact: "Read resource .hoocode/AGENTS.md".into(),
                absent: None,
            },
            Compact {
                title: "outside AGENTS.md",
                path: format!("{cwd}/../AGENTS.md"),
                compact: format!("Read resource {outside}"),
                absent: None,
            },
            Compact {
                title: "documentation",
                path: tools::read::readme_path().to_string_lossy().into_owned(),
                compact: "Read docs README.md".into(),
                absent: None,
            },
        ]
    }

    /// Eight lines of result: more than the peek budget.
    fn long_body() -> String {
        (1..=8)
            .map(|i| format!("Body line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_collapsed_read_shows_only_its_call_and_the_toggle_opens_it_whole() {
        let _g = lock();
        for s in compact_scenarios() {
            let mut c = component(
                "Read",
                &format!("tool-compact-{}", s.title),
                json!({"path": s.path}),
                Some(tools::read::definition()),
            );
            c.update_result(result(&long_body(), false), false);
            let collapsed = strip_all(&c.render(120));
            assert!(collapsed.contains(&s.compact), "{}: {collapsed}", s.title);
            if let Some(absent) = s.absent {
                assert!(!collapsed.contains(absent), "{}", s.title);
            }
            assert!(
                !collapsed.contains("Body line 1"),
                "{}: {collapsed}",
                s.title
            );
            c.set_expanded(true);
            let open = strip_all(&c.render(120));
            assert!(open.contains("Body line 8"), "{}: {open}", s.title);
            assert!(!open.contains("more lines"), "{}: {open}", s.title);
        }
    }

    /// Mission Control (brief C): the `:start-end` range left the call line
    /// for the step header's right side (`peek_right` shows `lines X–Y of Z`),
    /// so the call names the resource only.
    #[test]
    fn the_read_line_range_left_the_call_line_for_the_header_stats() {
        let _g = lock();
        let cwd = cwd();
        for (path, compact) in [
            (format!("{cwd}/attio/SKILL.md"), "[skill] attio"),
            (
                tools::read::readme_path().to_string_lossy().into_owned(),
                "Read docs README.md",
            ),
        ] {
            let mut c = component(
                "Read",
                "tool-compact-range",
                json!({"path": path, "offset": 120, "limit": 210}),
                Some(tools::read::definition()),
            );
            let collapsed = strip_all(&c.render(120));
            assert!(collapsed.contains(compact), "{collapsed}");
            assert!(!collapsed.contains(":120-329"), "{collapsed}");
            assert!(!collapsed.contains("to expand"), "{collapsed}");
        }
    }
}

mod body_toggle {
    use super::*;

    fn build(args: Value) -> ToolExecutionComponent {
        let def = ToolRenderDefinition {
            render_call: call_renderer("custom call"),
            render_result: Some(Rc::new(|_, options, _| {
                Ok(text(if options.expanded {
                    "RESULT BODY"
                } else {
                    "TRIMMED BODY"
                }))
            })),
        };
        let mut c = component("custom_tool", "view", args, Some(def));
        c.update_result(result("one\ntwo\nthree", false), false);
        c
    }

    /// A finished `Read` of `count` rows.
    fn read_of(count: usize) -> ToolExecutionComponent {
        let body: Vec<String> = (1..=count).map(|i| format!("row {i}")).collect();
        let mut c = component(
            "Read",
            "view-read",
            json!({"path": "notes.txt"}),
            Some(tools::read::definition()),
        );
        c.update_result(result(&body.join("\n"), false), false);
        c
    }

    #[test]
    fn a_collapsed_read_shows_no_body_and_the_toggle_opens_it_whole() {
        let _g = lock();
        let mut c = read_of(12);
        let collapsed = strip_all(&c.render(120));
        assert!(!collapsed.contains("row 1"), "{collapsed}");
        c.set_expanded(true);
        let open = strip_all(&c.render(120));
        assert!(open.contains("row 12"), "{open}");
        assert!(!open.contains("more lines"), "{open}");
    }

    #[test]
    fn a_streamed_read_shows_each_new_result_and_drops_the_one_before() {
        let _g = lock();
        let mut c = component(
            "Read",
            "stream-read",
            json!({"path": "notes.rs"}),
            Some(tools::read::definition()),
        );
        // Single view: the open toggle shows the live partial result.
        c.set_expanded(true);
        c.update_result(result("let old = 1;", false), true);
        assert!(strip_all(&c.render(120)).contains("old = 1"));
        c.update_result(result("let a = 1;\nlet b = 2;\nlet c = 3;", false), false);
        let rendered = strip_all(&c.render(120));
        assert!(rendered.contains("let c = 3;"), "{rendered}");
        assert!(!rendered.contains("old = 1"), "{rendered}");
    }

    #[test]
    fn a_collapsed_block_shows_only_its_call_line() {
        let _g = lock();
        let collapsed = strip_all(&build(json!({})).render(120));
        assert!(collapsed.contains("custom call"));
        assert!(!collapsed.contains("TRIMMED BODY"));
        assert!(!collapsed.contains("RESULT BODY"));
        assert!(!collapsed.contains('▸'));
        assert!(!collapsed.contains('▾'));
    }

    #[test]
    fn an_open_block_shows_the_whole_result_body() {
        let _g = lock();
        let mut c = build(json!({}));
        c.set_expanded(true);
        let open = strip_all(&c.render(120));
        assert!(open.contains("custom call"));
        assert!(open.contains("RESULT BODY"));
        assert!(!open.contains("TRIMMED BODY"));
    }

    #[test]
    fn a_failure_settles_collapsed_and_the_toggle_shows_why_it_failed() {
        let _g = lock();
        let def = ToolRenderDefinition {
            render_call: call_renderer("custom call"),
            render_result: result_renderer("WHY IT BROKE"),
        };
        let mut c = component(
            "custom_tool",
            "err",
            json!({"command": "bun test"}),
            Some(def),
        );
        c.update_result(result("boom", true), false);
        // A failed call settles collapsed and never opens itself.
        let shut = strip_all(&c.render(120));
        assert!(!shut.contains("WHY IT BROKE"), "{shut}");
        c.set_expanded(true);
        let open = strip_all(&c.render(120));
        assert!(open.contains("WHY IT BROKE"), "{open}");
    }

    #[test]
    fn a_tool_with_no_renderer_of_its_own_opens_whole_on_the_toggle() {
        let _g = lock();
        let lines: Vec<String> = (1..=PEEK_LINES + 4).map(|i| format!("line {i}")).collect();
        let def = ToolRenderDefinition {
            render_call: call_renderer("custom call"),
            ..base()
        };
        let mut c = component(
            "renderless_tool",
            "view-fallback",
            json!({"command": "npm run check"}),
            Some(def),
        );
        c.update_result(result(&lines.join("\n"), false), false);
        let collapsed = strip_all(&c.render(120));
        assert!(!collapsed.contains("line 1"), "{collapsed}");
        c.set_expanded(true);
        let open = strip_all(&c.render(120));
        assert!(open.contains(&format!("line {}", PEEK_LINES + 4)), "{open}");
        assert!(!open.contains("more lines"), "{open}");
    }
}

mod freeze {
    use super::*;

    fn finished(id: &str) -> ToolExecutionComponent {
        let mut c = component(
            "Read",
            id,
            json!({"path": "README.md"}),
            Some(tools::read::definition()),
        );
        c.update_result(result("hello world output", false), false);
        c
    }

    #[test]
    fn a_finished_block_is_freezable_a_partial_one_is_not() {
        let _g = lock();
        let mut c = component(
            "Read",
            "freeze-partial",
            json!({"path": "README.md"}),
            Some(tools::read::definition()),
        );
        c.update_result(result("partial", false), true);
        assert!(!c.is_freezable());
        c.update_result(result("final", false), false);
        assert!(c.is_freezable());
    }

    #[test]
    fn freezing_preserves_the_rendered_output_and_makes_the_block_immutable() {
        let _g = lock();
        let mut c = finished("freeze-preserve");
        // Freeze captures the open body; the toggle state travels with it.
        c.set_expanded(true);
        let before = c.render(120);
        assert!(strip_all(&before).contains("README.md"));
        c.freeze();
        assert_eq!(c.render(120), before);
        assert!(!c.is_freezable());
        c.update_result(result("SHOULD NOT APPEAR", false), false);
        c.invalidate();
        let after = strip_all(&c.render(120));
        assert!(!after.contains("SHOULD NOT APPEAR"));
        assert_eq!(after, strip_all(&before));
    }

    #[test]
    fn a_frozen_block_never_emits_a_line_wider_than_the_terminal() {
        let _g = lock();
        let mut c = finished("freeze-narrow");
        c.freeze();
        let snapshot = strip_all(&c.render(120));
        for width in [80u16, 40, 20, 10] {
            for line in c.render(width) {
                assert!(visible_width(&line) <= width as usize);
            }
        }
        assert_eq!(strip_all(&c.render(120)), snapshot);
    }
}

#[test]
fn chain_entry_counts_output_lines_without_the_trailing_newline() {
    let _g = lock();
    let counted = |output: &str| {
        let mut c = component("Shell", "c1", json!({}), None);
        c.update_result(result(output, false), false);
        c.chain_entry().output_lines
    };
    assert_eq!(counted("a\nb\n"), 2);
    assert_eq!(counted("a\nb"), 2);
    assert_eq!(counted("a\n\nb\n"), 3);
    assert_eq!(counted("a"), 1);
    assert_eq!(counted(""), 0);
    assert_eq!(counted("\n"), 0);
}

mod images {
    use super::*;
    use hoocode_ai_types::ImageContent;
    use hoocode_code_tui_widgets::render_utils::{kitty_image_key, KittyImageStore};
    use hoocode_tui_images::{ImageProtocol, TerminalCapabilities};

    fn jpeg(data: &str) -> Content {
        Content::Image(ImageContent {
            data: data.into(),
            media_type: "image/jpeg".into(),
        })
    }

    fn png(data: &str) -> Content {
        Content::Image(ImageContent {
            data: data.into(),
            media_type: "image/png".into(),
        })
    }

    fn store_component(store: KittyImageStore) -> ToolExecutionComponent {
        ToolExecutionComponent::new(
            "mystery",
            "conv",
            json!({}),
            ToolExecutionOptions {
                kitty_images: Some(store),
                ..ToolExecutionOptions::default()
            },
            Some(base()),
            &cwd(),
        )
    }

    fn settle(
        c: &mut ToolExecutionComponent,
        store: &KittyImageStore,
        png: Option<String>,
    ) -> bool {
        let needs = c.kitty_image_needs();
        assert_eq!(needs.len(), 1, "{needs:?}");
        assert!(store.begin(needs[0].key));
        store.finish(needs[0].key, png);
        c.note_kitty_image_settled(needs[0].key)
    }

    fn with_caps(images: Option<ImageProtocol>, f: impl FnOnce()) {
        hoocode_tui_images::set_capabilities(TerminalCapabilities {
            images,
            true_color: true,
            hyperlinks: false,
        });
        f();
        hoocode_tui_images::set_capabilities(TerminalCapabilities {
            images: None,
            true_color: true,
            hyperlinks: false,
        });
    }

    #[test]
    fn a_jpeg_under_kitty_keeps_its_line_in_the_open_block() {
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let mut c = component("mystery", "jpeg", json!({}), Some(base()));
            c.update_result(
                ToolResult {
                    content: vec![
                        Content::text("before"),
                        Content::Image(ImageContent {
                            data: "AAAA".into(),
                            media_type: "image/jpeg".into(),
                        }),
                    ],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            let open = strip_all(&c.render(120));
            assert!(open.contains("before"), "{open}");
            assert!(open.contains("[Image: image/jpeg]"), "{open}");
        });
    }

    #[test]
    fn converted_jpeg_replaces_its_line_with_a_picture() {
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let store = KittyImageStore::default();
            let mut c = store_component(store.clone());
            c.update_result(
                ToolResult {
                    content: vec![Content::text("before"), jpeg("AAAA")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            // Line before, and exactly one need for the app to start.
            assert!(strip_all(&c.render(120)).contains("[Image: image/jpeg]"));
            assert_eq!(c.kitty_image_needs().len(), 1);
            assert!(settle(&mut c, &store, Some("CONVERTED".into())));
            let raw = c.render(120).join("\n");
            assert!(raw.contains("\u{1b}_G"), "kitty picture drawn: {raw:?}");
            assert!(!strip_all(&c.render(120)).contains("[Image: image/jpeg]"));
            assert!(c.is_freezable());
            assert!(c.kitty_image_needs().is_empty(), "converted once");
            // Toggling images off brings the line back (and no picture);
            // back on, the picture returns.
            c.set_show_images(false);
            let off = c.render(120).join("\n");
            assert!(strip_all(&c.render(120)).contains("[Image: image/jpeg]"));
            assert!(!off.contains("\u{1b}_G"), "no picture while off: {off:?}");
            c.set_show_images(true);
            let on = c.render(120).join("\n");
            assert!(on.contains("\u{1b}_G"), "picture back on: {on:?}");
            assert!(!strip_all(&c.render(120)).contains("[Image: image/jpeg]"));
        });
    }

    #[test]
    fn a_block_frozen_before_conversion_keeps_its_line() {
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let store = KittyImageStore::default();
            let mut c = store_component(store.clone());
            c.update_result(
                ToolResult {
                    content: vec![jpeg("FFFF")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            let key = c.kitty_image_needs()[0].key;
            c.freeze();
            assert!(c.is_frozen());
            // The first render captures the lines (with the line).
            let captured = strip_all(&c.render(120));
            assert!(captured.contains("[Image: image/jpeg]"), "{captured}");
            // A job finishing afterwards is harmless: the captured
            // lines keep the line, no picture, no panic.
            assert!(store.begin(key));
            store.finish(key, Some("CONVERTED".into()));
            assert!(!c.note_kitty_image_settled(key));
            let open = strip_all(&c.render(120));
            assert!(open.contains("[Image: image/jpeg]"), "{open}");
            assert!(!c.render(120).join("\n").contains("\u{1b}_G"));
        });
    }

    #[test]
    fn failed_conversion_keeps_the_line() {
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let store = KittyImageStore::default();
            let mut c = store_component(store.clone());
            c.update_result(
                ToolResult {
                    content: vec![jpeg("BBBB")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            assert!(settle(&mut c, &store, None));
            let open = strip_all(&c.render(120));
            assert!(open.contains("[Image: image/jpeg]"), "{open}");
            assert!(c.kitty_image_needs().is_empty(), "no retry after failure");
        });
    }

    #[test]
    fn mixed_png_and_jpeg_all_draw_after_conversion() {
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let store = KittyImageStore::default();
            let mut c = store_component(store.clone());
            c.update_result(
                ToolResult {
                    content: vec![png("PNGDATA"), jpeg("JPEG")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            let needs = c.kitty_image_needs();
            assert_eq!(needs.len(), 1, "only the JPEG converts: {needs:?}");
            assert!(store.begin(needs[0].key));
            store.finish(needs[0].key, Some("CONVERTED".into()));
            assert!(c.note_kitty_image_settled(needs[0].key));
            let open = strip_all(&c.render(120));
            assert!(!open.contains("[Image:"), "{open}");
        });
    }

    #[test]
    fn iterm2_draws_the_original_jpeg_without_conversion() {
        let _g = lock();
        with_caps(Some(ImageProtocol::ITerm2), || {
            let store = KittyImageStore::default();
            let mut c = store_component(store.clone());
            c.update_result(
                ToolResult {
                    content: vec![jpeg("DDDD")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            assert!(c.kitty_image_needs().is_empty());
            let raw = c.render(120).join("\n");
            assert!(raw.contains("\u{1b}]1337;File="), "iterm2 bytes: {raw:?}");
            assert!(raw.contains("DDDD"), "original bytes unchanged: {raw:?}");
        });
    }

    #[test]
    fn stale_conversion_for_a_replaced_result_is_ignored() {
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let store = KittyImageStore::default();
            let mut c = store_component(store.clone());
            let old = jpeg("OLDOLD");
            c.update_result(
                ToolResult {
                    content: vec![old.clone()],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            let old_key = kitty_image_key(match &old {
                Content::Image(i) => i,
                _ => unreachable!(),
            });
            // The result is replaced while its conversion runs.
            c.update_result(
                ToolResult {
                    content: vec![jpeg("NEWNEW")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            assert!(store.begin(old_key));
            store.finish(old_key, Some("STALE".into()));
            assert!(!c.note_kitty_image_settled(old_key));
            let open = strip_all(&c.render(120));
            assert!(open.contains("[Image: image/jpeg]"), "{open}");
            // The replacement's own conversion still works.
            assert!(settle(&mut c, &store, Some("FRESH".into())));
            assert!(!strip_all(&c.render(120)).contains("[Image: image/jpeg]"));
        });
    }

    #[test]
    fn viewed_pictures_stay_and_are_never_needs_again() {
        // The store never evicts: converting B cannot displace A, so
        // both pictures stay drawn and neither is a need again.
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let convert = |store: &KittyImageStore, c: &mut ToolExecutionComponent, png: &str| {
                let needs = c.kitty_image_needs();
                assert_eq!(needs.len(), 1, "{needs:?}");
                assert!(store.begin(needs[0].key));
                store.finish(needs[0].key, Some(png.into()));
                assert!(c.note_kitty_image_settled(needs[0].key));
            };
            let store = KittyImageStore::default();
            let mut a = store_component(store.clone());
            a.update_result(
                ToolResult {
                    content: vec![jpeg("AAAA-JPEG")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            a.set_expanded(true);
            let mut b = store_component(store.clone());
            b.update_result(
                ToolResult {
                    content: vec![jpeg("BBBB-JPEG")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            b.set_expanded(true);
            convert(&store, &mut a, "AAAAAA");
            convert(&store, &mut b, "BBBBBB");
            for _ in 0..3 {
                assert!(a.kitty_image_needs().is_empty());
                assert!(b.kitty_image_needs().is_empty());
                assert!(!a.has_kitty_image_need() && !b.has_kitty_image_need());
            }
            assert!(a.render(120).join("\n").contains("\u{1b}_G"));
            assert!(b.render(120).join("\n").contains("\u{1b}_G"));
            assert!(!strip_all(&a.render(120)).contains("[Image:"));
            assert!(!strip_all(&b.render(120)).contains("[Image:"));
        });
    }

    #[test]
    fn show_images_toggled_on_later_starts_from_the_line() {
        let _g = lock();
        with_caps(Some(ImageProtocol::Kitty), || {
            let store = KittyImageStore::default();
            let mut c = store_component(store.clone());
            c.update_result(
                ToolResult {
                    content: vec![jpeg("EEEE")],
                    details: json!({}),
                    is_error: false,
                },
                false,
            );
            c.set_expanded(true);
            c.set_show_images(false);
            assert!(c.kitty_image_needs().is_empty());
            c.set_show_images(true);
            assert_eq!(c.kitty_image_needs().len(), 1);
            assert!(settle(&mut c, &store, Some("CONVERTED".into())));
            assert!(!strip_all(&c.render(120)).contains("[Image: image/jpeg]"));
        });
    }
}

mod result_fallback {
    use super::*;

    /// A registered tool with no result renderer: collapsed it shows only
    /// its call; open it shows the whole output. A trailing newline ends
    /// the last line, it adds none.
    #[test]
    fn counts_the_lines_left_out_without_the_trailing_newline() {
        let _g = lock();
        let mut c = component("mystery", "1", json!({}), Some(base()));
        c.update_result(result("a\nb\nc\nd\ne\nf\ng\n", false), false);
        let shut = lines_of(&mut c, 80).join("\n");
        assert!(!shut.contains('a'), "{shut}");
        c.set_expanded(true);
        let shown = lines_of(&mut c, 80).join("\n");
        assert!(shown.contains('g'), "{shown}");
        assert!(!shown.contains("more lines"), "{shown}");
    }
}
