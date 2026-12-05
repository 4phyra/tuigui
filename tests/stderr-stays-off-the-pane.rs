//! A diagnostic written to stderr does not reach the pane.
//!
//! fd 2 is the terminal the pane is drawn on, so anything that writes there — ffmpeg's
//! `av_log` is the one that did — lands in the middle of a frame and stays until the
//! next one. The session owns that descriptor and is the only side that can move it.
//!
//! The line is made on purpose (`--dbg-stderr-noise`, one fixed marker) rather than
//! waited for, because the real writer is a codec deciding to complain about a frame,
//! which no test can ask it to do. What is under test is the destination of fd 2, and
//! the marker proves nothing else: the pane must not show it, and the file must hold it.

#![cfg(target_os = "linux")]

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use termlens::Terminal;

/// What the switch writes, and what neither the pane nor the file may be missing.
const MARKER: &str = "STDERR-NOISE";

/// Where the session sends its own stderr. Named here as well as in `tui`'s library,
/// because the test's whole job is to look in the file the session chose.
fn stderr_log() -> PathBuf {
    std::env::temp_dir().join("tuigui-stderr.log")
}

#[test]
fn a_line_on_stderr_goes_to_a_file_and_not_the_pane() -> termlens::Result<()> {
    let runtime = common::runtime_dir("stderr-off-the-pane");
    let log = stderr_log();
    // A file left by an earlier run would make "it is in the file" true before the
    // session wrote anything.
    let _ = std::fs::remove_file(&log);

    let mut session = Terminal::builder()
        .size(80, 24)
        // What `tui` is: a terminal that speaks the graphics protocol. Without this the
        // capability probe goes unanswered, and the session waits for a reply that never
        // comes instead of drawing.
        .graphics(termlens::Graphics::Kitty)
        .cell_size(8, 16)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(60))
        .arg("--dbg-stderr-noise")
        .arg("sh")
        .arg("-c")
        .arg("printf 'the pane is live\\n'; sleep 1")
        .spawn(sibling("tui"))?;

    // The pane has drawn, so the session owns the terminal and the line was written
    // while it did.
    session.wait_until(|screen| screen.full_text().contains("the pane is live"))?;
    let pane = session.screen().full_text();
    assert!(
        !pane.contains(MARKER),
        "the session's stderr was drawn into the pane:\n{pane}"
    );

    // Read after the pane drew, and not in a loop: the line is written before the command
    // runs, so a file that will ever hold it holds it by the time the command's output is
    // on the screen.
    let written = std::fs::read_to_string(&log)
        .unwrap_or_else(|e| panic!("{} is not readable: {e}", log.display()));
    assert!(
        written.contains(MARKER),
        "{} holds no stderr line: {written:?}",
        log.display()
    );
    Ok(())
}

/// A binary of this workspace, beside the `tuigui` this test was built with.
///
/// `CARGO_BIN_EXE_*` is only defined for the package under test, and `tui` belongs to
/// another package, so the path is derived rather than handed over. A missing one is a
/// build that has not produced it, which is said here instead of as a session that
/// cannot start.
fn sibling(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_BIN_EXE_tuigui")).with_file_name(name);
    assert!(
        path.exists(),
        "{} is not beside tuigui; build the binaries first",
        path.display()
    );
    path
}
