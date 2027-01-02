//! Port of the pin's `test/startup-progress.test.ts`: the store (the footer rendering cases are
//! in `footer.rs`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::support::lock;
use hoocode_code_tui_app::startup_progress::{self, StartupProgress};

fn dl(key: &str, label: &str, received: u64, total: u64) -> StartupProgress {
    StartupProgress::Download {
        key: key.into(),
        label: label.into(),
        received_bytes: received,
        total_bytes: Some(total),
    }
}

fn keys() -> Vec<String> {
    startup_progress::list()
        .iter()
        .map(|e| e.key().to_string())
        .collect()
}

#[test]
fn set_list_keeps_entries_in_insertion_order() {
    let _g = lock(None);
    startup_progress::set(dl("alpha", "alpha", 1, 10));
    startup_progress::set(dl("beta", "beta", 2, 20));
    assert_eq!(keys(), ["alpha", "beta"]);
}

#[test]
fn updating_an_existing_key_replaces_in_place_without_reordering() {
    let _g = lock(None);
    startup_progress::set(dl("alpha", "alpha", 1, 10));
    startup_progress::set(dl("beta", "beta", 2, 20));
    startup_progress::set(dl("alpha", "alpha", 9, 10));
    assert_eq!(keys(), ["alpha", "beta"]);
    assert_eq!(startup_progress::list()[0], dl("alpha", "alpha", 9, 10));
}

#[test]
fn remove_drops_one_key_clear_wipes_all() {
    let _g = lock(None);
    startup_progress::set(dl("alpha", "alpha", 1, 10));
    startup_progress::set(dl("beta", "beta", 2, 20));
    startup_progress::remove("alpha");
    assert_eq!(keys(), ["beta"]);
    startup_progress::clear();
    assert!(startup_progress::list().is_empty());
}

#[test]
fn subscribe_fires_on_set_remove_clear_and_stops_after_unsubscribe() {
    let _g = lock(None);
    let n = Arc::new(AtomicUsize::new(0));
    let sink = n.clone();
    let sub = startup_progress::subscribe(move || {
        sink.fetch_add(1, Ordering::SeqCst);
    });
    startup_progress::set(dl("alpha", "alpha", 1, 10));
    startup_progress::remove("alpha");
    startup_progress::clear(); // already empty: no notification
    assert_eq!(n.load(Ordering::SeqCst), 2);
    sub.unsubscribe();
    startup_progress::set(dl("beta", "beta", 1, 2));
    assert_eq!(n.load(Ordering::SeqCst), 2);
}

#[test]
fn removing_an_unknown_key_does_not_notify() {
    let _g = lock(None);
    let n = Arc::new(AtomicUsize::new(0));
    let sink = n.clone();
    let sub = startup_progress::subscribe(move || {
        sink.fetch_add(1, Ordering::SeqCst);
    });
    startup_progress::remove("nope");
    assert_eq!(n.load(Ordering::SeqCst), 0);
    sub.unsubscribe();
}
