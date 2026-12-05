//! One slow frame does not leave the pane slow.
//!
//! The pace is seeded by the first picture placed and folded (alpha 1/8) afterwards, and the
//! client spaces its next picture by it. So a frame that took seconds — a pane the terminal
//! was not reading, a window in the background — is reported back to the client as the pace,
//! and the samples that would dilute it arrive at exactly the poisoned rate: a fraction of a
//! frame per second, for as long as the window lives.
//!
//! `--dbg-stall-first-frame-ms` is that frame, on purpose, without waiting for a window manager
//! to background anything. The measurement starts after the burst the stall queued — those
//! frames were already sent, so they say nothing about the pace — and the verdict is how many
//! the pane places in the second and a half that follow.

#![cfg(target_os = "linux")]

mod common;

use std::time::Duration;

use termlens::Terminal;

/// The stall: long enough that a pace seeded by it is seconds, which is what makes "recovered"
/// and "not" impossible to mistake for each other.
const STALL: Duration = Duration::from_secs(10);

/// After the stalled frame, before anything is counted: the frames the client sent while it was
/// waiting are placed in a burst, and that burst is not the pace.
const DRAIN: Duration = Duration::from_millis(500);

/// The window the rate is measured over, starting where the burst has ended.
const WINDOW: Duration = Duration::from_millis(1500);

/// Pictures the pane must place in [`WINDOW`] to count as recovered. A redrawing program
/// under a healthy pace gives about forty-five a second; a pace seeded by the stall gives
/// none, and one every ten seconds afterwards.
const PICTURES: u32 = 20;

#[test]
fn a_pane_recovers_within_two_seconds_of_a_stalled_frame() -> termlens::Result<()> {
    common::require_foot();
    let runtime = common::runtime_dir("stall-recovery");
    // A program that keeps drawing: every byte is damage, and damage is a picture. Without
    // something to place, "the pane is fast again" has nothing to measure.
    let runnable = common::script(
        "stall-recovery",
        "exec foot -- sh -c 'while :; do printf \"x\"; sleep 0.02; done'",
    );

    let mut session = Terminal::builder()
        .size(100, 40)
        .graphics(termlens::Graphics::Kitty)
        .cell_size(8, 16)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(120))
        // JPEG keeps this on every machine, hardware AV1 or not.
        .arg("--jpeg")
        .arg("--dbg-stall-first-frame-ms")
        .arg(STALL.as_millis().to_string())
        .arg(&runnable)
        .spawn(env!("CARGO_BIN_EXE_tuigui"))?;

    // The stall is over when the first picture is on the terminal: that placement is the one
    // that waited, and the pace was seeded from it.
    session.wait_until(|screen| screen.graphics().total() > 0)?;

    // Sleeping between probes, never to decide anything: the count below is the verdict.
    std::thread::sleep(DRAIN);
    let drained = placed(&mut session)?;
    std::thread::sleep(WINDOW);
    let after = placed(&mut session)?;

    let count = after.saturating_sub(drained);
    assert!(
        count >= PICTURES,
        "the pane placed {count} pictures in the {WINDOW:?} after a {STALL:?} frame, so the pace \
         it reported back to the client never recovered ({drained} pictures were placed by the \
         time the stall's own burst had drained). Screen:\n{}",
        session.screen().full_text()
    );
    Ok(())
}

/// The pictures the terminal has been sent so far, having read everything it has to say first.
fn placed(session: &mut Terminal) -> termlens::Result<u32> {
    session.wait_until(|_| true)?;
    Ok(session.screen().graphics().total())
}
