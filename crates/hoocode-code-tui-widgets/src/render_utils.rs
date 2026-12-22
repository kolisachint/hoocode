//! `core/tools/render-utils.ts`: helpers the tool renderers share.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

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

/// MIME types the app converts to PNG for Kitty (`hoocode-code-media`).
/// Anything else under Kitty keeps its placeholder line.
pub const KITTY_CONVERTIBLE_MIME_TYPES: [&str; 3] = ["image/jpeg", "image/webp", "image/gif"];

/// Whether Kitty needs a conversion for this type (the caller sends the
/// original bytes; iTerm2 and PNG never do).
fn kitty_needs_conversion(media_type: &str) -> bool {
    KITTY_CONVERTIBLE_MIME_TYPES.contains(&media_type)
}

/// Identity of one tool-result image for the conversion cache: a hash of
/// its type and bytes, so a replaced result (different bytes) can never
/// show the old picture, and the same image in two blocks converts once.
pub fn kitty_image_key(image: &ImageContent) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    image.media_type.hash(&mut hasher);
    image.data.hash(&mut hasher);
    hasher.finish()
}

/// One image waiting for its off-thread conversion. Carries no bytes:
/// the data is cloned from the block only when a job really starts
/// (`ToolExecutionComponent::kitty_image_data`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyImageNeed {
    pub key: u64,
    /// Index into the result content holding the image.
    pub content_index: usize,
}

#[derive(Clone)]
enum KittyEntry {
    Pending,
    Failed,
    Ready(Rc<str>),
}

/// In-memory cache of Kitty conversions (converted PNG base64 by image
/// key), shared by every tool block of the interactive session. Nothing
/// here reaches disk or the session file: the original bytes stay the
/// block's own. There is no eviction: a viewed picture stays for the
/// session (as a drawn PNG already does) and the whole map is freed
/// when the session is switched or cleared. Created by the app
/// (`mode/kitty_images.rs`), which runs the conversions off the UI
/// thread and calls [`KittyImageStore::finish`].
#[derive(Clone, Default)]
pub struct KittyImageStore {
    entries: Rc<RefCell<HashMap<u64, KittyEntry>>>,
}

impl std::fmt::Debug for KittyImageStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KittyImageStore")
            .field("entries", &self.entries.borrow().len())
            .finish_non_exhaustive()
    }
}

impl KittyImageStore {
    fn ready(&self, key: u64) -> Option<Rc<str>> {
        match self.entries.borrow().get(&key) {
            Some(KittyEntry::Ready(data)) => Some(data.clone()),
            _ => None,
        }
    }

    /// Whether `key` has no entry yet (never started, or cleared).
    pub fn is_missing(&self, key: u64) -> bool {
        !self.entries.borrow().contains_key(&key)
    }

    /// Mark `key` in flight. False when it is already pending, ready or
    /// failed: one conversion per image, however often it is seen.
    pub fn begin(&self, key: u64) -> bool {
        let mut entries = self.entries.borrow_mut();
        if entries.contains_key(&key) {
            return false;
        }
        entries.insert(key, KittyEntry::Pending);
        true
    }

    /// Record a conversion's outcome: `Some(png)` caches it, `None`
    /// marks it failed so its placeholder line stays for the session.
    /// A key with no pending entry is stale (cleared while the job ran)
    /// and is ignored.
    pub fn finish(&self, key: u64, png: Option<String>) {
        let mut entries = self.entries.borrow_mut();
        if !matches!(entries.get(&key), Some(KittyEntry::Pending)) {
            return;
        }
        let entry = match png {
            Some(png) => KittyEntry::Ready(Rc::from(png.as_str())),
            None => KittyEntry::Failed,
        };
        entries.insert(key, entry);
    }

    /// Frees every entry (session switched or cleared). In-flight jobs
    /// finishing afterwards find no pending entry and are ignored.
    pub fn clear(&self) {
        self.entries.borrow_mut().clear();
    }

    /// Drop a pending entry without an outcome (its job was abandoned
    /// before it started, e.g. the block's result was replaced): the
    /// image may start again when next seen.
    pub fn abandon(&self, key: u64) {
        let mut entries = self.entries.borrow_mut();
        if matches!(entries.get(&key), Some(KittyEntry::Pending)) {
            entries.remove(&key);
        }
    }
}

/// What drawing `image` means right now. The one predicate: the picture
/// (`ToolExecutionComponent`'s image children) and the `[Image: ...]`
/// placeholder (`get_text_output`) both ask here, so they cannot disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImagePlan {
    /// Draw the image's own bytes (iTerm2 any format; Kitty a PNG).
    Original,
    /// Draw this converted PNG (Kitty, conversion finished).
    Converted(Rc<str>),
    /// Not drawn: keep (or show) the `[Image: ...]` line.
    Placeholder,
}

impl ImagePlan {
    pub fn is_drawn(&self) -> bool {
        !matches!(self, ImagePlan::Placeholder)
    }
}

/// Whether `image` is drawn, with its key already computed (once per
/// result, never per rebuild).
pub fn image_plan_keyed(
    image: &ImageContent,
    key: u64,
    caps: TerminalCapabilities,
    show_images: bool,
    store: Option<&KittyImageStore>,
) -> ImagePlan {
    let Some(protocol) = caps.images else {
        return ImagePlan::Placeholder;
    };
    if !show_images || image.data.is_empty() || image.media_type.is_empty() {
        return ImagePlan::Placeholder;
    }
    // iTerm2 takes the original bytes of every format, unchanged.
    if protocol != ImageProtocol::Kitty || image.media_type == "image/png" {
        return ImagePlan::Original;
    }
    if !kitty_needs_conversion(&image.media_type) {
        return ImagePlan::Placeholder;
    }
    match store {
        Some(store) => match store.ready(key) {
            Some(png) => ImagePlan::Converted(png),
            None => ImagePlan::Placeholder,
        },
        None => ImagePlan::Placeholder,
    }
}

/// Every content entry's image key (`Some` for images), computed once
/// per result and cached by the result's memo: hashing the full
/// base64 per rebuild was the hot path this replaces.
pub fn kitty_image_keys(content: &[Content]) -> Vec<Option<u64>> {
    content
        .iter()
        .map(|c| match c {
            Content::Image(image) => Some(kitty_image_key(image)),
            _ => None,
        })
        .collect()
}

/// The not-yet-started conversions among `content` (deduplicated by
/// key). The app starts these off the UI thread when their block is
/// on screen; no image bytes are cloned here.
pub fn kitty_image_needs(
    content: &[Content],
    keys: &[Option<u64>],
    caps: TerminalCapabilities,
    show_images: bool,
    store: &KittyImageStore,
) -> Vec<KittyImageNeed> {
    if !show_images || caps.images != Some(ImageProtocol::Kitty) {
        return Vec::new();
    }
    let mut seen: HashSet<u64> = HashSet::new();
    let mut needs = Vec::new();
    for (index, content) in content.iter().enumerate() {
        let Content::Image(image) = content else {
            continue;
        };
        if image.data.is_empty()
            || image.media_type.is_empty()
            || !kitty_needs_conversion(&image.media_type)
        {
            continue;
        }
        let Some(Some(key)) = keys.get(index) else {
            continue;
        };
        let key = *key;
        if seen.insert(key) && store.is_missing(key) {
            needs.push(KittyImageNeed {
                key,
                content_index: index,
            });
        }
    }
    needs
}

/// The text blocks (ANSI stripped, sanitized), plus a placeholder per
/// image when images are not drawn. A converted Kitty image loses its
/// line here exactly when [`image_plan_keyed`] draws its picture;
/// `keys` are the result memo's cached per-entry image keys.
pub(crate) fn get_text_output_keyed(
    content: Option<&[Content]>,
    keys: Option<&[Option<u64>]>,
    show_images: bool,
    store: Option<&KittyImageStore>,
) -> String {
    let Some(content) = content else {
        return String::new();
    };
    let mut texts = Vec::new();
    let mut images: Vec<(usize, &ImageContent)> = Vec::new();
    for (index, c) in content.iter().enumerate() {
        match c {
            Content::Text(t) => texts.push(t),
            Content::Image(i) => images.push((index, i)),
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
        .filter(|(index, img)| {
            let key = keys.and_then(|ks| ks.get(*index)).copied().flatten();
            !image_plan_keyed(
                img,
                key.unwrap_or_else(|| kitty_image_key(img)),
                caps,
                show_images,
                store,
            )
            .is_drawn()
        })
        .map(|(_, img)| {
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

    use super::{
        get_text_output_keyed, image_plan_keyed, kitty_image_key, kitty_image_keys,
        kitty_image_needs, replace_tabs, ImagePlan, KittyImageStore,
    };

    fn get_text_output(content: Option<&[Content]>, show_images: bool) -> String {
        get_text_output_keyed(content, None, show_images, None)
    }

    fn get_text_output_with_store(
        content: Option<&[Content]>,
        show_images: bool,
        store: Option<&KittyImageStore>,
    ) -> String {
        let keys = content.map(kitty_image_keys);
        get_text_output_keyed(content, keys.as_deref(), show_images, store)
    }

    fn image_plan(
        image: &ImageContent,
        caps: TerminalCapabilities,
        show_images: bool,
        store: Option<&KittyImageStore>,
    ) -> ImagePlan {
        image_plan_keyed(image, kitty_image_key(image), caps, show_images, store)
    }

    fn img(media_type: &str, data: &str) -> ImageContent {
        ImageContent {
            data: data.into(),
            media_type: media_type.into(),
        }
    }

    fn kitty_caps() -> TerminalCapabilities {
        TerminalCapabilities {
            images: Some(ImageProtocol::Kitty),
            true_color: true,
            hyperlinks: true,
        }
    }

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
    fn converted_jpeg_loses_its_line_and_plans_a_picture() {
        set_capabilities(kitty_caps());
        let store = KittyImageStore::default();
        let jpeg = img("image/jpeg", "AAAA");
        let key = kitty_image_key(&jpeg);
        // Before conversion: placeholder line, one need.
        let content = vec![Content::text("before"), Content::Image(jpeg.clone())];
        let text = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(text.contains("[Image: image/jpeg]"), "{text:?}");
        assert_eq!(
            image_plan(&jpeg, kitty_caps(), true, Some(&store)),
            ImagePlan::Placeholder
        );
        let needs = kitty_image_needs(
            &content,
            &super::kitty_image_keys(&content),
            kitty_caps(),
            true,
            &store,
        );
        assert_eq!(needs.len(), 1);
        assert_eq!(needs[0].key, key);
        // After: the plan draws the converted PNG and the line is gone.
        assert!(store.begin(key));
        assert!(!store.begin(key), "one conversion per image");
        store.finish(key, Some("PNGDATA".into()));
        assert_eq!(
            image_plan(&jpeg, kitty_caps(), true, Some(&store)),
            ImagePlan::Converted(std::rc::Rc::from("PNGDATA"))
        );
        let text = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(!text.contains("[Image:"), "{text:?}");
        assert!(kitty_image_needs(
            &content,
            &super::kitty_image_keys(&content),
            kitty_caps(),
            true,
            &store
        )
        .is_empty());
        reset_capabilities_cache();
    }

    #[test]
    fn failed_conversion_keeps_the_line_permanently() {
        set_capabilities(kitty_caps());
        let store = KittyImageStore::default();
        let jpeg = img("image/jpeg", "BBBB");
        let content = vec![Content::Image(jpeg.clone())];
        let key = kitty_image_key(&jpeg);
        assert!(store.begin(key));
        store.finish(key, None);
        assert_eq!(
            image_plan(&jpeg, kitty_caps(), true, Some(&store)),
            ImagePlan::Placeholder
        );
        assert!(kitty_image_needs(
            &content,
            &super::kitty_image_keys(&content),
            kitty_caps(),
            true,
            &store
        )
        .is_empty());
        let text = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(text.contains("[Image: image/jpeg]"), "{text:?}");
        reset_capabilities_cache();
    }

    #[test]
    fn mixed_png_and_jpeg_under_kitty_draws_both_after_conversion() {
        set_capabilities(kitty_caps());
        let store = KittyImageStore::default();
        let png = img("image/png", "PNGX");
        let jpeg = img("image/jpeg", "JPEG");
        assert_eq!(
            image_plan(&png, kitty_caps(), true, Some(&store)),
            ImagePlan::Original
        );
        let key = kitty_image_key(&jpeg);
        assert!(store.begin(key));
        store.finish(key, Some("CONVERTED".into()));
        let content = vec![Content::Image(png), Content::Image(jpeg)];
        let text = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(!text.contains("[Image:"), "{text:?}");
        reset_capabilities_cache();
    }

    #[test]
    fn iterm2_plan_never_converts() {
        let store = KittyImageStore::default();
        let jpeg = img("image/jpeg", "CCCC");
        let caps = TerminalCapabilities {
            images: Some(ImageProtocol::ITerm2),
            ..kitty_caps()
        };
        assert_eq!(
            image_plan(&jpeg, caps, true, Some(&store)),
            ImagePlan::Original
        );
        let content = vec![Content::Image(jpeg)];
        assert!(kitty_image_needs(
            &content,
            &super::kitty_image_keys(&content),
            caps,
            true,
            &store
        )
        .is_empty());
    }

    #[test]
    fn viewed_pictures_stay_for_the_session_and_clear_frees_all() {
        // No eviction: both payloads stay, however large.
        let store = KittyImageStore::default();
        let a = kitty_image_key(&img("image/jpeg", "aaaa"));
        let b = kitty_image_key(&img("image/jpeg", "bbbb"));
        assert!(store.begin(a) && store.begin(b));
        store.finish(a, Some("A".repeat(100)));
        store.finish(b, Some("B".repeat(200)));
        assert!(!store.is_missing(a) && !store.is_missing(b));
        assert!(!store.begin(a), "ready is never a need again");
        store.clear();
        assert!(store.is_missing(a) && store.is_missing(b));
    }

    #[test]
    fn converted_image_line_returns_when_show_images_is_off() {
        set_capabilities(kitty_caps());
        let store = KittyImageStore::default();
        let jpeg = img("image/jpeg", "AAAA");
        let content = vec![Content::Image(jpeg.clone())];
        let key = kitty_image_key(&jpeg);
        assert!(store.begin(key));
        store.finish(key, Some("PNGDATA".into()));
        // On: picture, no line. Off: line back, no picture. On again:
        // the picture is back (the store kept it).
        let on = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(!on.contains("[Image:"), "{on:?}");
        let off = get_text_output_with_store(Some(&content), false, Some(&store));
        assert!(off.contains("[Image: image/jpeg]"), "{off:?}");
        let on_again = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(!on_again.contains("[Image:"), "{on_again:?}");
        reset_capabilities_cache();
    }

    #[test]
    fn stale_finish_after_clear_is_ignored() {
        let store = KittyImageStore::default();
        let a = kitty_image_key(&img("image/jpeg", "aaaa"));
        assert!(store.begin(a));
        store.clear();
        store.finish(a, Some("LATE".into()));
        assert!(store.is_missing(a));
    }

    #[test]
    fn show_images_off_needs_no_conversion() {
        let store = KittyImageStore::default();
        let content = vec![Content::Image(img("image/jpeg", "AAAA"))];
        assert!(kitty_image_needs(
            &content,
            &super::kitty_image_keys(&content),
            kitty_caps(),
            false,
            &store
        )
        .is_empty());
    }

    #[test]
    fn replace_tabs_expands_to_the_render_tab_width() {
        let spaces = " ".repeat(RENDER_TAB_WIDTH);
        assert_eq!(replace_tabs("a\tb"), format!("a{spaces}b"));
        assert_eq!(visible_width(&replace_tabs("\t")), RENDER_TAB_WIDTH);
    }
}
