//! The Slint demo through a whole session: `tuigui` runs `slint-scene` inside the
//! compositor, and what reaches this terminal is the frames.
//!
//! `slint-scene` is a kiosk client: it opens three windows, two popups each, and a popup
//! nested in one of them, all by itself, then closes them in the reverse of the order it
//! opened them. Nothing here clicks; a session that needs a click is a session this demo
//! cannot run in.
//!
//! The scene is built by `just slint-test`. This test only runs it, and says so when the
//! binary is not there.

#![cfg(target_os = "linux")]

mod common;

use std::path::PathBuf;
use std::time::Duration;

use termlens::{Graphics, Terminal};

/// The pane the whole session is measured in.
const SIZE: (u16, u16) = (100, 40);

/// The demo, next to the workspace's own binaries so a `cargo build` produces both.
fn scene_binary() -> PathBuf {
    let tuigui = PathBuf::from(env!("CARGO_BIN_EXE_tuigui"));
    let scene = tuigui.with_file_name("slint-scene");
    assert!(
        scene.exists(),
        "{} is missing; build it with `cargo build -p slint-scene --features scene`",
        scene.display()
    );
    scene
}

#[test]
fn the_slint_scene_streams_and_closes_itself() -> termlens::Result<()> {
    let runtime = common::runtime_dir("slint-scene");
    let scene = scene_binary();

    let mut session = Terminal::builder()
        .size(SIZE.0, SIZE.1)
        // What `tui` is: a terminal that speaks the graphics protocol. Without this the
        // capability probe goes unanswered and the client's first transmit waits forever.
        .graphics(Graphics::Kitty)
        // A picture is placed in cells, and the pane's box is computed from them.
        .cell_size(8, 16)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(60))
        // The session's plumbing, not the codec: JPEG keeps this test on every machine.
        .arg("--jpeg")
        .arg(&scene)
        .spawn(env!("CARGO_BIN_EXE_tuigui"))?;

    // The first picture reaches this terminal as an escape, and this is where the escape
    // is read: the form the session sent, not a rendering of it.
    session.wait_until(|screen| screen.graphics().total() > 0)?;

    // The scene closes itself, window by window, and the session ends with it: a demo
    // that closes its own windows must not leave the session reporting a window that is
    // gone.
    let status = session.wait_exit_for(Duration::from_secs(30))?;
    assert!(
        status.success(),
        "the session ended with the scene: {status:?}\n{}",
        session.screen().full_text()
    );
    Ok(())
}
