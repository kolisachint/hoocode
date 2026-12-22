//! Kitty-protocol display conversions for JPEG/WebP/GIF tool images.
//!
//! The Kitty protocol takes PNG or raw pixels, so other formats are
//! converted to PNG off the UI thread (`hoocode-code-media`) the first
//! time their block is on screen, and cached (in memory only, byte
//! bounded) in the widgets' `KittyImageStore`. Until a conversion
//! finishes — and permanently when it fails — the block keeps its
//! `[Image: ...]` line; the shared `image_plan` predicate in the
//! widgets keeps picture and line in agreement.
//!
//! Visibility: the renderer lays out the whole transcript each frame
//! and the `Tui` windows it, so the app decides visibility from the
//! last frame's layout (`scroll_view::chat_folds` + `fold_buffer_row`
//! against the pinned top, or the tail screenful while live), plus one
//! screen of margin above the window so a body whose header scrolled
//! just off the top still converts. That margin is the only overreach:
//! at most one extra screenful above what is visible starts converting;
//! before the first frame the newest screenful (by fold header row) is
//! treated as visible. Conversions run only in the interactive mode
//! (this module exists only there: print/json/rpc/app-server/subagent
//! processes never build a `Mode`), only when the protocol is Kitty and
//! `show_images` is on, and only in full-screen mode: in the inline
//! screen finished lines are already in the terminal's own scrollback
//! and cannot be redrawn, so a late picture could not replace its line
//! (PNG under Kitty is drawn at first paint there, unchanged). While
//! the attached subagent view is up the main transcript is not on
//! screen, so nothing starts.
//!
//! Scroll stability: a converted picture is taller than its line. In a
//! pinned view the top row index does not move, so rows above the
//! picture stay put and only rows below shift. In the live tail view
//! the picture pushes earlier rows up, as a PNG already does today.
//! A finished conversion is cached, so it cannot move a block in and
//! out of view repeatedly: visibility only ever *starts* work for
//! images with no store entry, and `begin` makes that once.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use hoocode_code_tui_widgets::render_utils::KittyImageStore;
use hoocode_code_tui_widgets::tool_execution::ToolExecutionComponent;
use hoocode_tui_images::{get_capabilities, ImageProtocol};

use super::AppEvent;
use crate::mode::Mode;

/// Conversions running at once on the tools pool. Resuming a session
/// (or scrolling fast) must not fan out unbounded decode work.
const MAX_CONCURRENT_CONVERSIONS: usize = 2;

/// The session's conversion state: the widgets' cache plus the jobs
/// started from here. `generation` bumps when the cache is freed, so a
/// job finishing for a switched-away session is ignored.
/// A queued conversion: where its bytes live, resolved (and cloned)
/// only when the job really starts.
enum KittyJobSource {
    BlockImage {
        block: Rc<RefCell<ToolExecutionComponent>>,
        content_index: usize,
    },
}

struct QueuedKittyJob {
    key: u64,
    media_type: Rc<str>,
    source: KittyJobSource,
}

#[derive(Default)]
pub(super) struct KittyConversionState {
    pub(super) store: KittyImageStore,
    queue: VecDeque<QueuedKittyJob>,
    inflight: usize,
    generation: u64,
}

impl KittyConversionState {
    /// Frees the cache and forgets queued/running bookkeeping.
    pub(super) fn clear(&mut self) {
        self.store.clear();
        self.queue.clear();
        self.inflight = 0;
        self.generation += 1;
    }
}

/// Tool-call ids whose block header is in the visible window (plus one
/// screen of margin above it), from the last frame's layout.
fn visible_block_ids(mode: &Mode) -> HashSet<String> {
    let width = mode.tui.transcript_width();
    let folds = crate::scroll_view::chat_folds(&mode.transcript.chat, width);
    let view = mode.tui.transcript_view_rows().max(1);
    let pinned = mode.tui.get_scroll_position();
    let (start, end) = match pinned {
        Some((top, _, height)) => (top, top + height),
        None => {
            let total = mode.tui.transcript_total_rows();
            (total - view, total)
        }
    };
    let use_buffer = pinned.is_some() || mode.tui.transcript_total_rows() > 0;
    let max_header = folds
        .iter()
        .filter_map(|f| f.header_row())
        .max()
        .unwrap_or(0);
    let mut visible = HashSet::new();
    for fold in &folds {
        let on_screen = if use_buffer {
            match crate::scroll_view::fold_buffer_row(
                &mode.tui,
                &mode.transcript.chat,
                mode.scroll_body.as_ref(),
                &fold.fold.id,
            ) {
                // One screen above the window counts too: an expanded
                // body can be visible while its header is just above.
                Some(row) => row >= start - view && row < end,
                None => fallback_visible(fold.header_row(), max_header, view),
            }
        } else {
            fallback_visible(fold.header_row(), max_header, view)
        };
        if on_screen {
            visible.insert(fold.fold.id.clone());
        }
    }
    visible
}

/// Before the first frame there is no layout: treat the newest
/// screenful of fold headers as the visible tail.
fn fallback_visible(header: Option<usize>, max_header: usize, view: i64) -> bool {
    match header {
        Some(row) => row + view as usize + view as usize >= max_header,
        None => false,
    }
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
                    media_type: need.media_type,
                    source: KittyJobSource::BlockImage {
                        block: block.clone(),
                        content_index: need.content_index,
                    },
                });
            }
        }
    }
    jobs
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
            let data = match &job.source {
                KittyJobSource::BlockImage {
                    block,
                    content_index,
                } => block.borrow().kitty_image_data(*content_index, job.key),
            };
            let Some(data) = data else {
                self.kitty_images.store.abandon(job.key);
                continue;
            };
            self.kitty_images.inflight += 1;
            let generation = self.kitty_images.generation;
            let key = job.key;
            let media_type: String = job.media_type.to_string();
            self.off_ui_thread(
                move || {
                    hoocode_code_media::convert_image_to_png(&data, &media_type)
                        .map(|converted| converted.data)
                },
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
    /// redraw. A stale generation (session switched) is dropped.
    pub(super) fn kitty_conversion_done(&mut self, generation: u64, key: u64, png: Option<String>) {
        if generation != self.kitty_images.generation {
            return;
        }
        self.kitty_images.inflight = self.kitty_images.inflight.saturating_sub(1);
        self.kitty_images.store.finish(key, png);
        let mut changed = false;
        for block in self.tool_blocks() {
            changed |= block.borrow_mut().note_kitty_image_settled(key);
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
    use serde_json::json;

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
        assert_eq!(state.store.ready_bytes(), 3);
        let generation = state.generation;
        state.clear();
        assert_eq!(state.store.ready_bytes(), 0);
        assert!(state.store.is_missing(key));
        assert_ne!(state.generation, generation);
        // A late finish for the old generation finds no pending entry.
        state.store.finish(key, Some("LATE".into()));
        assert!(state.store.is_missing(key));
    }
}
