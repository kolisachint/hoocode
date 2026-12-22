//! Kitty-protocol display conversions for JPEG/WebP/GIF tool images.
//!
//! The Kitty protocol takes PNG or raw pixels, so other formats are
//! converted to PNG off the UI thread (`hoocode-code-media`) the first
//! time their block is on screen, and cached (in memory only, for the
//! session) in the widgets' `KittyImageStore`. Until a conversion
//! finishes — and permanently when it fails — the block keeps its
//! `[Image: ...]` line; the shared `image_plan_keyed` predicate in the
//! widgets keeps picture and line in agreement.
//!
//! Visibility: the renderer lays out the whole transcript each frame
//! and the `Tui` windows it, so the app decides visibility from the
//! last frame's layout: a block spans from its fold header row to the
//! next fold's header (the last to the end of the chat), and converts
//! when that span overlaps the visible window (the pinned top, or the
//! tail screenful while live). Before the first frame nothing is
//! visible. Conversions run only in the interactive mode (this module
//! exists only there: print/json/rpc/app-server/subagent processes
//! never build a `Mode`), only when the protocol is Kitty and
//! `show_images` is on, and only in full-screen mode: in the inline
//! screen finished lines are already in the terminal's own scrollback
//! and cannot be redrawn, so a late picture could not replace its line
//! (blocks there are built with no store; a PNG under Kitty is drawn
//! at first paint, unchanged). While the attached subagent view is up
//! the main transcript is not on screen, so nothing starts.
//!
//! Scroll stability: a converted picture is taller than its line. In a
//! pinned view the top row index does not move, so rows above the
//! picture stay put and only rows below shift. In the live tail view
//! the picture pushes earlier rows up, as a PNG already does today.
//! A finished conversion is cached for the session, so it cannot move
//! a block in and out of view repeatedly: visibility only ever starts
//! work for images with no store entry, and `begin` makes that once.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use hoocode_code_tui_widgets::render_utils::KittyImageStore;
use hoocode_code_tui_widgets::tool_execution::ToolExecutionComponent;
use hoocode_tui_images::{get_capabilities, ImageProtocol};
use hoocode_tui_render::Component as _;

use super::AppEvent;
use crate::mode::Mode;

/// Conversions running at once on the tools pool. Resuming a session
/// (or scrolling fast) must not fan out unbounded decode work.
const MAX_CONCURRENT_CONVERSIONS: usize = 2;

/// A queued conversion: the block and content index its bytes live at,
/// resolved (and cloned) only when the job really starts.
struct QueuedKittyJob {
    key: u64,
    block: Rc<RefCell<ToolExecutionComponent>>,
    content_index: usize,
}

/// The session's conversion state: the widgets' cache plus the jobs
/// started from here. `generation` bumps when the cache is freed, so a
/// job finishing for a switched-away session is ignored (but still
/// counted down).
#[derive(Default)]
pub(super) struct KittyConversionState {
    pub(super) store: KittyImageStore,
    queue: VecDeque<QueuedKittyJob>,
    inflight: usize,
    generation: u64,
}

impl KittyConversionState {
    /// Frees the cache and forgets queued work. Running jobs keep
    /// counting against the cap until they report (stale generation).
    pub(super) fn clear(&mut self) {
        self.store.clear();
        self.queue.clear();
        self.generation += 1;
    }
}

/// Ids whose `[start, end)` span overlaps the window `(wstart, wend)`.
fn ids_overlapping(rows: &[(String, i64, i64)], wstart: i64, wend: i64) -> HashSet<String> {
    rows.iter()
        .filter(|(_, start, end)| *start < wend && *end > wstart)
        .map(|(id, _, _)| id.clone())
        .collect()
}

/// Tool-call ids whose span overlaps the visible window, from the last
/// frame's layout. A block's span ends at the earlier of the next
/// fold's header and the next chat child's start, so text after the
/// block does not count as the block (the last fold's span ends at the
/// end of the chat). The chat base row is computed once. Computed
/// fresh on every pump pass that has an unstarted need (callers gate
/// on that); the walk is linear in the fold count.
fn visible_block_ids(mode: &Mode) -> HashSet<String> {
    let width = mode.tui.transcript_width();
    let view = mode.tui.transcript_view_rows().max(1);
    let (start, end) = match mode.tui.get_scroll_position() {
        Some((top, _, height)) => (top, top + height),
        None => {
            let total = mode.tui.transcript_total_rows();
            (total - view, total)
        }
    };
    let folds = crate::scroll_view::chat_folds(&mode.transcript.chat, width);
    let base = crate::scroll_view::chat_base_row(
        &mode.tui,
        &mode.transcript.chat,
        mode.scroll_body.as_ref(),
    );
    let Some(base) = base else {
        return HashSet::new();
    };
    // The last fold's span ends at the end of the chat: the painted
    // total, or (before the first Tui paint) the chat's rendered rows.
    let chat_end = if mode.tui.transcript_total_rows() > 0 {
        mode.tui.transcript_total_rows()
    } else {
        base + mode.transcript.chat.borrow_mut().render(width).len() as i64
    };
    let (children, offsets) = {
        let chat = mode.transcript.chat.borrow();
        (
            chat.children().to_vec(),
            chat.child_row_offsets(width),
        )
    };
    let mut rows: Vec<(String, i64, i64)> = Vec::new();
    for (index, fold) in folds.iter().enumerate() {
        let Some(header) = fold.header_row() else {
            continue;
        };
        let span_start = base + header as i64;
        let mut span_end = chat_end;
        if let Some(next) = folds.get(index + 1).and_then(|f| f.header_row()) {
            span_end = span_end.min(base + next as i64);
        }
        let host_index = children
            .iter()
            .position(|c| std::rc::Rc::ptr_eq(c, &fold.host));
        if let (Some(host_index), Some(offsets)) = (host_index, &offsets) {
            if let Some(next_offset) = offsets.get(host_index + 1) {
                span_end = span_end.min(base + *next_offset as i64);
            }
        }
        rows.push((fold.fold.id.clone(), span_start, span_end));
    }
    ids_overlapping(&rows, start, end)
}

/// The conversions to start for `blocks` whose ids are in `visible`:
/// each visible block's not-yet-started needs, deduplicated by key.
/// Starting marks the store entry pending, so a later call (the block
/// still visible) starts nothing more for that image.
fn visible_jobs(
    blocks: &[Rc<RefCell<ToolExecutionComponent>>],
    visible: &HashSet<String>,
) -> Vec<QueuedKittyJob> {
    let mut seen = HashSet::new();
    let mut jobs = Vec::new();
    for block in blocks {
        let needs: Vec<_> = {
            let borrowed = block.borrow();
            if !visible.contains(borrowed.tool_call_id()) {
                continue;
            }
            borrowed.kitty_image_needs()
        };
        for need in needs {
            if seen.insert(need.key) {
                jobs.push(QueuedKittyJob {
                    key: need.key,
                    block: block.clone(),
                    content_index: need.content_index,
                });
            }
        }
    }
    jobs
}

/// Convert one image, turning any decoder panic into a plain failure
/// so every started job reports an outcome and frees its slot.
fn run_conversion(data: &str) -> Option<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hoocode_code_media::convert_image_to_png(data)
    }))
    .ok()
    .flatten()
}

impl Mode {
    /// The store new tool blocks are built with.
    pub(super) fn kitty_image_store(&self) -> KittyImageStore {
        self.kitty_images.store.clone()
    }

    /// Freed when the session is switched or cleared
    /// (`render_current_session_state`): converted pictures leave with
    /// the old transcript, and late jobs are ignored by generation.
    pub(super) fn clear_kitty_images(&mut self) {
        self.kitty_images.clear();
    }

    /// Start conversions for on-screen blocks, up to the concurrency
    /// cap. Called once per loop pass before painting; a no-op unless
    /// the protocol is Kitty, `show_images` is on, the screen is
    /// full-screen and no attached view covers the transcript.
    pub(super) fn pump_kitty_images(&mut self) {
        if self.attached.is_some()
            || !self.show_images
            || !self.tui.fullscreen()
            || get_capabilities().images != Some(ImageProtocol::Kitty)
        {
            return;
        }
        self.start_kitty_jobs();
        if self.kitty_images.inflight >= MAX_CONCURRENT_CONVERSIONS
            || !self.kitty_images.queue.is_empty()
        {
            return;
        }
        // Cheap pre-check before any layout work: a session with no
        // unstarted need pays only cached-key/store lookups per pass.
        let blocks = self.tool_blocks();
        if !blocks.iter().any(|b| b.borrow().has_kitty_image_need()) {
            return;
        }
        let visible = visible_block_ids(self);
        for job in visible_jobs(&blocks, &visible) {
            if self.kitty_images.store.begin(job.key) {
                self.kitty_images.queue.push_back(job);
            }
        }
        self.start_kitty_jobs();
    }

    /// Start queued jobs up to the concurrency cap, cloning each
    /// image's bytes only as its job starts. A job whose block result
    /// no longer holds the image is abandoned (store entry dropped).
    fn start_kitty_jobs(&mut self) {
        while self.kitty_images.inflight < MAX_CONCURRENT_CONVERSIONS {
            let Some(job) = self.kitty_images.queue.pop_front() else {
                break;
            };
            let Some(data) = job
                .block
                .borrow()
                .kitty_image_data(job.content_index, job.key)
            else {
                self.kitty_images.store.abandon(job.key);
                continue;
            };
            self.kitty_images.inflight += 1;
            let generation = self.kitty_images.generation;
            let key = job.key;
            self.off_ui_thread(
                move || run_conversion(&data),
                move |png| AppEvent::KittyImageConverted {
                    generation,
                    key,
                    png,
                },
            );
        }
    }

    /// A conversion job ended, on the UI thread: cache it, refresh the
    /// blocks holding that image (a replaced result ignores it), and
    /// redraw. A stale generation (session switched) still counts the
    /// job down but drops its picture.
    pub(super) fn kitty_conversion_done(&mut self, generation: u64, key: u64, png: Option<String>) {
        self.kitty_images.inflight = self.kitty_images.inflight.saturating_sub(1);
        if generation != self.kitty_images.generation {
            return;
        }
        self.kitty_images.store.finish(key, png);
        let mut changed = false;
        for block in self.tool_blocks() {
            changed |= block.borrow_mut().note_kitty_image_settled(key);
        }
        // The parked transcript (behind an attached view) holds blocks
        // whose memoized text must lose its line too.
        if let Some(attached) = &self.attached {
            for block in attached.parked_blocks() {
                changed |= block.borrow_mut().note_kitty_image_settled(key);
            }
        }
        if changed {
            self.dirty.set(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_ai_types::{Content, ImageContent};
    use hoocode_code_tui_widgets::tool_execution::ToolExecutionOptions;
    use hoocode_code_tui_widgets::tool_signal::ToolResult;
    use hoocode_tui_images::{reset_capabilities_cache, set_capabilities, TerminalCapabilities};
    use hoocode_tui_render::Component;
    use serde_json::json;

    const TINY_PNG: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGD4DwABBAEAX+XDSwAAAABJRU5ErkJggg==";

    fn block(id: &str, store: &KittyImageStore, data: &str) -> Rc<RefCell<ToolExecutionComponent>> {
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let mut block = ToolExecutionComponent::new(
            "Read",
            id,
            json!({}),
            ToolExecutionOptions {
                kitty_images: Some(store.clone()),
                ..ToolExecutionOptions::default()
            },
            None,
            "/work",
        );
        block.update_result(
            ToolResult {
                content: vec![Content::Image(ImageContent {
                    data: data.into(),
                    media_type: "image/jpeg".into(),
                })],
                details: json!(null),
                is_error: false,
            },
            false,
        );
        Rc::new(RefCell::new(block))
    }

    fn kitty() {
        set_capabilities(TerminalCapabilities {
            images: Some(ImageProtocol::Kitty),
            true_color: true,
            hyperlinks: true,
        });
    }

    #[test]
    fn off_screen_image_starts_no_conversion_and_scrolling_in_starts_one() {
        kitty();
        let store = KittyImageStore::default();
        let blocks = vec![block("call-1", &store, "AAAA")];
        // Off screen: nothing starts, and the store stays missing.
        let off: HashSet<String> = HashSet::new();
        assert!(visible_jobs(&blocks, &off).is_empty());
        assert_eq!(blocks[0].borrow().kitty_image_needs().len(), 1);
        // Scrolled into view: exactly one need, started once.
        let on: HashSet<String> = ["call-1".to_string()].into_iter().collect();
        let needs = visible_jobs(&blocks, &on);
        assert_eq!(needs.len(), 1);
        assert!(store.begin(needs[0].key));
        assert!(
            visible_jobs(&blocks, &on).is_empty(),
            "pending: no second start"
        );
        assert!(!store.begin(needs[0].key));
        reset_capabilities_cache();
    }

    #[test]
    fn same_image_in_two_visible_blocks_starts_once() {
        kitty();
        let store = KittyImageStore::default();
        let blocks = vec![block("a", &store, "SAME"), block("b", &store, "SAME")];
        let on: HashSet<String> = ["a".to_string(), "b".to_string()].into_iter().collect();
        assert_eq!(visible_jobs(&blocks, &on).len(), 1);
        reset_capabilities_cache();
    }

    #[test]
    fn session_switch_frees_the_cache_state() {
        let mut state = KittyConversionState::default();
        let key = 42;
        assert!(state.store.begin(key));
        state.store.finish(key, Some("PNG".into()));
        assert!(!state.store.is_missing(key));
        let generation = state.generation;
        state.clear();
        assert!(state.store.is_missing(key));
        assert_ne!(state.generation, generation);
        // A late finish for the old generation finds no pending entry.
        state.store.finish(key, Some("LATE".into()));
        assert!(state.store.is_missing(key));
    }

    #[test]
    fn a_corrupt_image_fails_without_panicking() {
        assert_eq!(run_conversion("AAAA"), None);
        assert_eq!(run_conversion("not base64!!"), None);
    }

    /// A Mode over a temp cwd, with one tool block holding one image,
    /// laid out at the transcript width and pinned where `top` says.
    fn mode_with_image_block(data: &str, top: i64) -> (Mode, Rc<RefCell<ToolExecutionComponent>>) {
        kitty();
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let dir = std::env::temp_dir().join(format!(
            "kitty-pump-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut mode = super::super::test_support::test_mode_in(None, dir);
        let block = mode.new_tool_block("Read", "call-1", json!({}), None, None);
        block.borrow_mut().update_result(
            ToolResult {
                content: vec![Content::Image(ImageContent {
                    data: data.into(),
                    media_type: "image/jpeg".into(),
                })],
                details: json!(null),
                is_error: false,
            },
            false,
        );
        block.borrow_mut().set_expanded(true);
        // 100 blank rows above the block, so pinning at the top puts
        // it off screen (a paint reclamps the pin to the transcript).
        let spacer = super::super::handle(hoocode_tui_components::Spacer::new(100));
        mode.transcript
            .chat
            .borrow_mut()
            .add_child(super::super::as_component(&spacer));
        mode.attach_tool_block(block.clone());
        let width = mode.tui.transcript_width();
        match &mode.scroll_body {
            Some(body) => {
                body.borrow_mut().render(width);
            }
            None => {
                mode.transcript.chat.borrow_mut().render(width);
            }
        }
        mode.tui.restore_scroll_top(Some(top));
        (mode, block)
    }

    /// Waits for the next conversion event on the mode's channel.
    fn next_conversion(mode: &Mode) -> (u64, u64, Option<String>) {
        use std::time::Duration;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            assert!(std::time::Instant::now() < deadline, "conversion event");
            match mode.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(AppEvent::KittyImageConverted {
                    generation,
                    key,
                    png,
                }) => return (generation, key, png),
                Ok(_) => continue,
                Err(_) => continue,
            }
        }
    }

    #[test]
    fn pump_off_screen_starts_nothing_scrolled_in_starts_one() {
        // Pinned at the top, block 100 rows below: no job starts.
        let (mut mode, block) = mode_with_image_block(TINY_PNG, 0);
        mode.pump_kitty_images();
        assert_eq!(mode.kitty_images.inflight, 0);
        assert!(mode.kitty_images.queue.is_empty());
        assert_eq!(block.borrow().kitty_image_needs().len(), 1);
        // Scrolled down to the block: exactly one job starts, once.
        mode.tui.restore_scroll_top(Some(80));
        mode.pump_kitty_images();
        mode.pump_kitty_images();
        let started = mode.kitty_images.inflight + mode.kitty_images.queue.len();
        assert_eq!(started, 1, "one conversion, however often pumped");
        // Completion redraws the block with the picture.
        let (generation, key, png) = next_conversion(&mode);
        assert!(png.is_some(), "tiny png converts");
        mode.kitty_conversion_done(generation, key, png);
        assert_eq!(mode.kitty_images.inflight, 0);
        let rows = block.borrow_mut().render(100);
        assert!(rows.join("\n").contains("\u{1b}_G"), "picture drawn");
        assert!(
            !hoocode_tui_util::strip_vt_control_characters(&rows.join("\n")).contains("[Image:"),
            "line replaced"
        );
        assert!(block.borrow().kitty_image_needs().is_empty());
        reset_capabilities_cache();
    }

    #[test]
    fn live_tail_view_height_decides_just_above_the_view() {
        // The harness terminal is fixed-size and never paints, so the
        // height change is exercised on the overlap function with the
        // two live windows (total - view .. total) it produces.
        let rows = vec![("call-1".to_string(), 90, 100)];
        let total = 200;
        assert!(ids_overlapping(&rows, total - 36, total).is_empty());
        assert!(ids_overlapping(&rows, total - 150, total).contains("call-1"));
    }

    #[test]
    fn block_above_window_with_text_on_screen_starts_nothing() {
        // Block at the top, 100 rows of text after it, window pinned
        // over the text only: the block's span ends at the next chat
        // child, so it does not overlap and nothing starts.
        kitty();
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        let dir = std::env::temp_dir().join(format!(
            "kitty-span-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut mode = super::super::test_support::test_mode_in(None, dir);
        let block = mode.new_tool_block("Read", "call-1", json!({}), None, None);
        block.borrow_mut().update_result(
            ToolResult {
                content: vec![Content::Image(ImageContent {
                    data: TINY_PNG.into(),
                    media_type: "image/jpeg".into(),
                })],
                details: json!(null),
                is_error: false,
            },
            false,
        );
        block.borrow_mut().set_expanded(true);
        mode.attach_tool_block(block.clone());
        let spacer = super::super::handle(hoocode_tui_components::Spacer::new(100));
        mode.transcript
            .chat
            .borrow_mut()
            .add_child(super::super::as_component(&spacer));
        let width = mode.tui.transcript_width();
        match &mode.scroll_body {
            Some(body) => {
                body.borrow_mut().render(width);
            }
            None => {
                mode.transcript.chat.borrow_mut().render(width);
            }
        }
        mode.tui.restore_scroll_top(Some(50));
        assert!(
            !visible_block_ids(&mode).contains("call-1"),
            "span ends at the next chat child, above the window"
        );
        mode.pump_kitty_images();
        assert_eq!(mode.kitty_images.inflight, 0);
        assert!(mode.kitty_images.queue.is_empty());
        assert_eq!(block.borrow().kitty_image_needs().len(), 1);
        reset_capabilities_cache();
    }

    #[test]
    fn pump_failed_job_frees_its_slot_and_keeps_the_line() {
        let (mut mode, block) = mode_with_image_block("AAAA", 80);
        mode.pump_kitty_images();
        assert_eq!(mode.kitty_images.inflight, 1);
        let (generation, key, png) = next_conversion(&mode);
        assert_eq!(png, None, "corrupt data fails");
        mode.kitty_conversion_done(generation, key, png);
        assert_eq!(mode.kitty_images.inflight, 0, "slot freed on failure");
        assert!(block.borrow().kitty_image_needs().is_empty(), "no retry");
        let rows = block.borrow_mut().render(100);
        assert!(
            hoocode_tui_util::strip_vt_control_characters(&rows.join("\n"))
                .contains("[Image: image/jpeg]"),
            "line stays"
        );
        reset_capabilities_cache();
    }
}
