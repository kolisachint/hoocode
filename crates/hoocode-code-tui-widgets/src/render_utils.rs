//! `core/tools/render-utils.ts`: helpers the tool renderers share.

use hoocode_ai_types::{Content, ImageContent};
use hoocode_code_tool_bash::shell::{sanitize_binary_output, strip_ansi};
use hoocode_code_tui_theme::theme;
use hoocode_tui_images::{
    get_capabilities, get_image_dimensions, image_fallback, ImageProtocol, TerminalCapabilities,
};
use serde_json::Value;

/// `str(value)`: a string as itself, `null`/missing as `""`, anything else
/// as `None` (an invalid argument).
pub fn str_arg(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => None,
    }
}

/// `args?.a ?? args?.b`: the first key present and not `null`.
pub fn arg_or<'a>(args: &'a Value, first: &str, second: &str) -> Option<&'a Value> {
    match args.get(first) {
        Some(Value::Null) | None => args.get(second),
        some => some,
    }
}

/// `replaceTabs`: tabs become the render tab width, as the other render
/// surfaces expand them.
pub fn replace_tabs(text: &str) -> String {
    text.replace('\t', &" ".repeat(hoocode_tui_util::RENDER_TAB_WIDTH))
}

/// `normalizeDisplayText`.
pub fn normalize_display_text(text: &str) -> String {
    text.replace('\r', "")
}

/// Whether `image` is drawn as a picture: the terminal speaks an image
/// protocol, `show_images` is on, the image has data and a type, and Kitty
/// (PNG only) gets a PNG. Every place that decides on drawing an image asks
/// here, so a skipped image always keeps its text placeholder.
pub fn image_is_drawn(image: &ImageContent, caps: TerminalCapabilities, show_images: bool) -> bool {
    let Some(protocol) = caps.images else {
        return false;
    };
    if !show_images || image.data.is_empty() || image.media_type.is_empty() {
        return false;
    }
    protocol != ImageProtocol::Kitty || image.media_type == "image/png"
}

/// `getTextOutput`: the text blocks (ANSI stripped, sanitized), plus a
/// placeholder per image when images are not drawn.
pub fn get_text_output(content: Option<&[Content]>, show_images: bool) -> String {
    let Some(content) = content else {
        return String::new();
    };
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for c in content {
        match c {
            Content::Text(t) => texts.push(t),
            Content::Image(i) => images.push(i),
            _ => {}
        }
    }
    let mut output = texts
        .iter()
        .map(|t| sanitize_binary_output(&strip_ansi(&t.text)).replace('\r', ""))
        .collect::<Vec<_>>()
        .join("\n");
    let caps = get_capabilities();
    let indicators = images
        .iter()
        .filter(|img| !image_is_drawn(img, caps, show_images))
        .map(|img| {
            let mime = if img.media_type.is_empty() {
                "image/unknown"
            } else {
                img.media_type.as_str()
            };
            let dims = if img.data.is_empty() || img.media_type.is_empty() {
                None
            } else {
                get_image_dimensions(&img.data, &img.media_type)
            };
            image_fallback(mime, dims, None)
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !indicators.is_empty() {
        output = if output.is_empty() {
            indicators
        } else {
            format!("{output}\n{indicators}")
        };
    }
    output
}

/// `invalidArgText`.
pub fn invalid_arg_text() -> String {
    theme().fg("error", "[invalid arg]")
}

#[cfg(test)]
mod tests {
    use hoocode_ai_types::{Content, ImageContent};
    use hoocode_tui_images::{
        reset_capabilities_cache, set_capabilities, ImageProtocol, TerminalCapabilities,
    };
    use hoocode_tui_util::{visible_width, RENDER_TAB_WIDTH};

    use super::{get_text_output, replace_tabs};

    fn image(media_type: &str) -> Content {
        Content::Image(ImageContent {
            data: "AAAA".into(),
            media_type: media_type.into(),
        })
    }

    fn with_images(images: Option<ImageProtocol>, f: impl FnOnce(&[Content])) {
        set_capabilities(TerminalCapabilities {
            images,
            true_color: true,
            hyperlinks: true,
        });
        let content = [
            Content::text("before"),
            image("image/png"),
            image("image/jpeg"),
        ];
        f(&content);
        reset_capabilities_cache();
    }

    #[test]
    fn kitty_leaves_a_line_for_a_jpeg() {
        with_images(Some(ImageProtocol::Kitty), |content| {
            let jpeg = &[content[0].clone(), content[2].clone()];
            let text = get_text_output(Some(jpeg), true);
            assert!(text.contains("[Image: image/jpeg]"), "{text:?}");
        });
    }

    #[test]
    fn kitty_draws_a_png_with_no_line() {
        with_images(Some(ImageProtocol::Kitty), |content| {
            let png = &content[..2];
            let text = get_text_output(Some(png), true);
            assert!(!text.contains("[Image:"), "{text:?}");
        });
    }

    #[test]
    fn kitty_mixed_result_leaves_a_line_for_the_jpeg_only() {
        with_images(Some(ImageProtocol::Kitty), |content| {
            let text = get_text_output(Some(content), true);
            assert!(text.contains("[Image: image/jpeg]"), "{text:?}");
            assert!(!text.contains("[Image: image/png]"), "{text:?}");
        });
    }

    #[test]
    fn iterm2_draws_a_jpeg_with_no_line() {
        with_images(Some(ImageProtocol::ITerm2), |content| {
            let text = get_text_output(Some(content), true);
            assert!(!text.contains("[Image:"), "{text:?}");
        });
    }

    #[test]
    fn images_off_leaves_a_line_for_every_image() {
        with_images(None, |content| {
            let text = get_text_output(Some(content), true);
            assert!(text.contains("[Image: image/png]"), "{text:?}");
            assert!(text.contains("[Image: image/jpeg]"), "{text:?}");
        });
    }

    #[test]
    fn show_images_off_leaves_a_line_for_an_otherwise_drawable_image() {
        with_images(Some(ImageProtocol::Kitty), |content| {
            let png = &content[..2];
            let text = get_text_output(Some(png), false);
            assert!(text.contains("[Image: image/png]"), "{text:?}");
        });
    }

    #[test]
    fn replace_tabs_expands_to_the_render_tab_width() {
        let spaces = " ".repeat(RENDER_TAB_WIDTH);
        assert_eq!(replace_tabs("a\tb"), format!("a{spaces}b"));
        assert_eq!(visible_width(&replace_tabs("\t")), RENDER_TAB_WIDTH);
    }
}
