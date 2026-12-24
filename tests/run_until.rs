mod common;

use egui_kittest::Harness;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Default)]
struct State {
    store: Arc<AtomicBool>,
    drawn: bool,
}

#[test]
fn the_screen_shows_what_changed_after_the_last_frame_of_a_wait() {
    let mut h = Harness::new_ui_state(
        |_, s: &mut State| s.drawn = s.store.load(Ordering::SeqCst),
        State::default(),
    );
    common::run_until(&mut h, "the store", Duration::from_secs(5), |s| {
        s.store.store(true, Ordering::SeqCst);
        true
    });
    assert!(h.state().drawn);
}
