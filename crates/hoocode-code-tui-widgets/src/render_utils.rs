//! `core/tools/render-utils.ts`: helpers the tool renderers share.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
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
    pub media_type: Rc<str>,
}

#[derive(Clone)]
enum KittyEntry {
    Pending,
    Failed,
    Ready(Rc<String>),
}

struct KittyInner {
    entries: HashMap<u64, KittyEntry>,
    /// Ready keys, least recently used first.
    lru: VecDeque<u64>,
    ready_bytes: usize,
    cap_bytes: usize,
}

/// In-memory cache of Kitty conversions (converted PNG base64 by image
/// key), shared by every tool block of the interactive session. Nothing
/// here reaches disk or the session file: the original bytes stay the
/// block's own. Bounded by [`KittyImageStore::DEFAULT_CAP_BYTES`] of
/// converted payload; the least recently used entry is evicted past it
/// (its `[Image: ...]` line shows again until it is converted again).
/// Created by the app (`mode/kitty_images.rs`), which runs the
/// conversions off the UI thread and calls [`KittyImageStore::finish`].
#[derive(Clone)]
pub struct KittyImageStore {
    inner: Rc<RefCell<KittyInner>>,
}

impl std::fmt::Debug for KittyImageStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KittyImageStore")
            .field("ready_bytes", &self.ready_bytes())
            .finish_non_exhaustive()
    }
}

impl Default for KittyImageStore {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAP_BYTES)
    }
}

impl KittyImageStore {
    /// Total converted payload kept: enough for a screenful of photos
    /// (~1-2 MB of PNG base64 each after the 1200 px cap), small next to
    /// the session's own message payloads.
    pub const DEFAULT_CAP_BYTES: usize = 32 * 1024 * 1024;

    pub fn new(cap_bytes: usize) -> Self {
        Self {
            inner: Rc::new(RefCell::new(KittyInner {
                entries: HashMap::new(),
                lru: VecDeque::new(),
                ready_bytes: 0,
                cap_bytes,
            })),
        }
    }

    /// Converted PNG base64 for `key`, marked recently used.
    fn ready(&self, key: u64) -> Option<Rc<String>> {
        let mut inner = self.inner.borrow_mut();
        let Some(KittyEntry::Ready(data)) = inner.entries.get(&key) else {
            return None;
        };
        let data = data.clone();
        if let Some(pos) = inner.lru.iter().position(|k| *k == key) {
            inner.lru.remove(pos);
        }
        inner.lru.push_back(key);
        Some(data)
    }

    fn is_failed(&self, key: u64) -> bool {
        matches!(
            self.inner.borrow().entries.get(&key),
            Some(KittyEntry::Failed)
        )
    }

    /// Whether `key` has no entry yet (never started, or evicted/cleared).
    pub fn is_missing(&self, key: u64) -> bool {
        !self.inner.borrow().entries.contains_key(&key)
    }

    /// Mark `key` in flight. False when it is already pending, ready or
    /// failed: one conversion per image, however often it is seen.
    pub fn begin(&self, key: u64) -> bool {
        let mut inner = self.inner.borrow_mut();
        if inner.entries.contains_key(&key) {
            return false;
        }
        inner.entries.insert(key, KittyEntry::Pending);
        true
    }

    /// Record a conversion's outcome: `Some(png)` caches it (evicting the
    /// least recently used ready entries past the byte cap; a single
    /// payload over the cap is not cached and reads as failed), `None`
    /// marks it failed so its placeholder line stays for the session.
    /// A key with no pending entry is stale (cleared or evicted while the
    /// job ran) and is ignored.
    pub fn finish(&self, key: u64, png: Option<String>) {
        let mut inner = self.inner.borrow_mut();
        if !matches!(inner.entries.get(&key), Some(KittyEntry::Pending)) {
            return;
        }
        let Some(png) = png.filter(|p| p.len() <= inner.cap_bytes) else {
            inner.entries.insert(key, KittyEntry::Failed);
            return;
        };
        let bytes = png.len();
        inner.entries.insert(key, KittyEntry::Ready(Rc::new(png)));
        inner.lru.push_back(key);
        inner.ready_bytes += bytes;
        while inner.ready_bytes > inner.cap_bytes {
            let Some(old) = inner.lru.pop_front() else {
                break;
            };
            if let Some(KittyEntry::Ready(data)) = inner.entries.remove(&old) {
                inner.ready_bytes -= data.len();
            }
        }
    }

    /// Frees every entry (session switched or cleared). In-flight jobs
    /// finishing afterwards find no pending entry and are ignored.
    pub fn clear(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.entries.clear();
        inner.lru.clear();
        inner.ready_bytes = 0;
    }

    /// Converted payload bytes currently cached (the cap bound).
    pub fn ready_bytes(&self) -> usize {
        self.inner.borrow().ready_bytes
    }

    /// Drop a pending entry without an outcome (its job was abandoned
    /// before it started, e.g. the block's result was replaced): the
    /// image may start again when next seen.
    pub fn abandon(&self, key: u64) {
        let mut inner = self.inner.borrow_mut();
        if matches!(inner.entries.get(&key), Some(KittyEntry::Pending)) {
            inner.entries.remove(&key);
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
    Converted(Rc<String>),
    /// Not drawn: keep (or show) the `[Image: ...]` line.
    Placeholder,
}

impl ImagePlan {
    pub fn is_drawn(&self) -> bool {
        !matches!(self, ImagePlan::Placeholder)
    }
}

/// [`image_plan_keyed`] hashing the image itself (tests and one-off
/// callers; the hot paths pass the key cached on the result).
pub fn image_plan(
    image: &ImageContent,
    caps: TerminalCapabilities,
    show_images: bool,
    store: Option<&KittyImageStore>,
) -> ImagePlan {
    image_plan_keyed(image, kitty_image_key(image), caps, show_images, store)
}

/// [`image_plan`] with the image's key already computed (once per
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

/// Whether `image` (key already computed) still waits on a conversion
/// that may yet draw it: Kitty, shown, convertible type, and neither
/// ready nor failed. Such a block must not freeze (freezing releases
/// the original bytes a later conversion needs) and its placeholder
/// line stays meanwhile.
pub fn kitty_conversion_unresolved(
    image: &ImageContent,
    key: u64,
    caps: TerminalCapabilities,
    show_images: bool,
    store: Option<&KittyImageStore>,
) -> bool {
    if !show_images || image.data.is_empty() || image.media_type.is_empty() {
        return false;
    }
    if caps.images != Some(ImageProtocol::Kitty) || !kitty_needs_conversion(&image.media_type) {
        return false;
    }
    let Some(store) = store else {
        return false;
    };
    !store.is_failed(key) && store.ready(key).is_none()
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
/// key, excluding keys in `drawn` — images the block already draws
/// from its own retention are never needs again, however the shared
/// cache evicts). The app starts these off the UI thread when their
/// block is on screen; no image bytes are cloned here.
pub fn kitty_image_needs(
    content: &[Content],
    keys: &[Option<u64>],
    caps: TerminalCapabilities,
    show_images: bool,
    store: &KittyImageStore,
    drawn: &HashSet<u64>,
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
        if seen.insert(key) && !drawn.contains(&key) && store.is_missing(key) {
            needs.push(KittyImageNeed {
                key,
                content_index: index,
                media_type: Rc::from(image.media_type.as_str()),
            });
        }
    }
    needs
}

/// `getTextOutput`: the text blocks (ANSI stripped, sanitized), plus a
/// placeholder per image when images are not drawn.
pub fn get_text_output(content: Option<&[Content]>, show_images: bool) -> String {
    get_text_output_with_store(content, show_images, None)
}

/// [`get_text_output`] under a conversion store: a converted Kitty image
/// loses its line here exactly when [`image_plan`] draws its picture.
pub fn get_text_output_with_store(
    content: Option<&[Content]>,
    show_images: bool,
    store: Option<&KittyImageStore>,
) -> String {
    let keys = content.map(kitty_image_keys);
    get_text_output_keyed(
        content,
        keys.as_deref(),
        show_images,
        store,
        &HashSet::new(),
    )
}

/// [`get_text_output_with_store`] with each image's key precomputed
/// (the result memo's cached keys; `None` hashes per image).
/// `drawn` holds keys the block already draws from its own retention:
/// like a store hit, they lose their line however the cache evicts.
pub(crate) fn get_text_output_keyed(
    content: Option<&[Content]>,
    keys: Option<&[Option<u64>]>,
    show_images: bool,
    store: Option<&KittyImageStore>,
    drawn: &HashSet<u64>,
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
            let is_drawn = key.is_some_and(|k| drawn.contains(&k))
                || image_plan_keyed(
                    img,
                    key.unwrap_or_else(|| kitty_image_key(img)),
                    caps,
                    show_images,
                    store,
                )
                .is_drawn();
            !is_drawn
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
        get_text_output, get_text_output_with_store, image_plan, kitty_image_key,
        kitty_image_needs, replace_tabs, ImagePlan, KittyImageStore,
    };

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
        let store = KittyImageStore::new(1 << 20);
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
            &Default::default(),
        );
        assert_eq!(needs.len(), 1);
        assert_eq!(needs[0].key, key);
        // After: the plan draws the converted PNG and the line is gone.
        assert!(store.begin(key));
        assert!(!store.begin(key), "one conversion per image");
        store.finish(key, Some("PNGDATA".into()));
        assert_eq!(
            image_plan(&jpeg, kitty_caps(), true, Some(&store)),
            ImagePlan::Converted(std::rc::Rc::new("PNGDATA".to_string()))
        );
        let text = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(!text.contains("[Image:"), "{text:?}");
        assert!(kitty_image_needs(
            &content,
            &super::kitty_image_keys(&content),
            kitty_caps(),
            true,
            &store,
            &Default::default()
        )
        .is_empty());
    }

    #[test]
    fn failed_conversion_keeps_the_line_permanently() {
        let store = KittyImageStore::new(1 << 20);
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
            &store,
            &Default::default()
        )
        .is_empty());
        let text = get_text_output_with_store(Some(&content), true, Some(&store));
        assert!(text.contains("[Image: image/jpeg]"), "{text:?}");
    }

    #[test]
    fn mixed_png_and_jpeg_under_kitty_draws_both_after_conversion() {
        let store = KittyImageStore::new(1 << 20);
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
    }

    #[test]
    fn iterm2_plan_never_converts() {
        let store = KittyImageStore::new(1 << 20);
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
            &store,
            &Default::default()
        )
        .is_empty());
    }

    #[test]
    fn cache_bound_evicts_least_recently_used() {
        // Cap fits one 6-byte payload.
        let store = KittyImageStore::new(6);
        let a = kitty_image_key(&img("image/jpeg", "aaaa"));
        let b = kitty_image_key(&img("image/jpeg", "bbbb"));
        assert!(store.begin(a) && store.begin(b));
        store.finish(a, Some("AAAAAA".into()));
        store.finish(b, Some("BBBBBB".into()));
        assert_eq!(store.ready_bytes(), 6);
        assert!(!store.is_missing(b));
        assert!(store.is_missing(a), "evicted image may convert again");
        // An evicted image seen again starts a fresh conversion.
        assert!(store.begin(a));
    }

    #[test]
    fn oversized_payload_is_not_cached_and_clear_frees_all() {
        let store = KittyImageStore::new(4);
        let a = kitty_image_key(&img("image/jpeg", "aaaa"));
        assert!(store.begin(a));
        store.finish(a, Some("TOO-BIG".into()));
        assert_eq!(store.ready_bytes(), 0);
        assert!(!store.is_missing(a), "reads as failed, line stays");
        store.clear();
        assert!(store.is_missing(a));
        assert_eq!(store.ready_bytes(), 0);
    }

    #[test]
    fn stale_finish_after_clear_is_ignored() {
        let store = KittyImageStore::new(1 << 20);
        let a = kitty_image_key(&img("image/jpeg", "aaaa"));
        assert!(store.begin(a));
        store.clear();
        store.finish(a, Some("LATE".into()));
        assert!(store.is_missing(a));
    }

    #[test]
    fn show_images_off_needs_no_conversion() {
        let store = KittyImageStore::new(1 << 20);
        let content = vec![Content::Image(img("image/jpeg", "AAAA"))];
        assert!(kitty_image_needs(
            &content,
            &super::kitty_image_keys(&content),
            kitty_caps(),
            false,
            &store,
            &Default::default()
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
