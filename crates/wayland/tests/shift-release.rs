//! A modifier the seat synthesizes for a chord must not outlive it.
//!
//! The seat has no keyboard of its own. A chord arrives as one key event whose mask names
//! the modifiers, and the seat presses those keys around it so the client sees a real
//! sequence. A terminal reports the mask that was held at the moment of each event, so a
//! user who lets go of Shift before the letter sends the letter's release with no Shift in
//! it. A seat that releases only the modifiers the *release* names leaves the synthesized
//! Shift down, and every key after that is uppercase.
//!
//! The session here says it is told about releases, which is the case that breaks: where
//! it is not told, inferring a release lifts any key nobody renewed, and the leak is
//! covered up. So this is the shape of session the bug needs, and the tuigui-level tests
//! cannot produce it: their terminal never answers the capability probe.

#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use wayland::{Code, Key, KeyState, KeyboardEvent, Modifiers, Options, WaylandServer};

/// How long each wait is allowed before it is reported as the thing that did not happen.
const DEADLINE: Duration = Duration::from_secs(20);

/// A key event as the terminal describes one: a position, a character, and the mask that
/// was held while it happened.
fn key(character: &str, state: KeyState, modifiers: Modifiers) -> KeyboardEvent {
    KeyboardEvent {
        state,
        key: Key::Character(character.into()),
        code: Code::KeyA,
        modifiers,
        ..Default::default()
    }
}

/// The keysyms `wev` printed, and whether each was a press.
///
/// Only the pairs that are complete count: the log is read while it is being written, and
/// half an event is not an event.
fn seen(log: &str) -> Vec<(bool, u32)> {
    let mut out = Vec::new();
    let mut pending: Option<bool> = None;
    for line in log.lines() {
        if line.contains("] key: ") {
            let Some(tail) = line.rsplit("key: ").next() else {
                continue;
            };
            pending = tail
                .split("state: ")
                .nth(1)
                .and_then(|state| state.split(' ').next())
                .and_then(|state| state.parse::<u32>().ok())
                .map(|state| state == 1);
        } else if line.contains("sym: ") {
            let keysym = line
                .split('(')
                .nth(1)
                .and_then(|rest| rest.split(')').next())
                .and_then(|keysym| keysym.trim().parse::<u32>().ok());
            if let (Some(pressed), Some(keysym)) = (pending.take(), keysym) {
                out.push((pressed, keysym));
            }
        }
    }
    out
}

#[test]
fn a_shift_released_before_its_key_does_not_stay_down() {
    let runnable = std::process::Command::new("wev").arg("-h").output();
    assert!(
        runnable.is_ok(),
        "wev is not runnable here; run this test inside `nix develop`"
    );

    let log = std::env::temp_dir().join("tuigui-shift-release.log");
    let _ = std::fs::remove_file(&log);

    let mut server = WaylandServer::new(Options {
        resolution: (320, 240),
        default_window_size: (320, 240),
        dpi: 1.0,
        refresh_hz: 60,
        // The session is told about releases, so nothing infers them.
        key_releases_reported: true,
        fullscreen: true,
    })
    .expect("a Wayland session");

    // `stdbuf` because `wev` block-buffers its stdio when it writes to a file, so the log
    // would otherwise be empty until the process ends.
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(format!(
        "exec stdbuf -oL -eL wev -f wl_keyboard > {} 2>&1",
        log.display()
    ));
    let _client = server.spawn(command).expect("spawn wev");

    let admitted = Instant::now() + DEADLINE;
    let window = loop {
        server.step(Duration::from_millis(2));
        if let Some(window) = server.root_tree() {
            break window;
        }
        assert!(
            Instant::now() < admitted,
            "wev mapped no window within {DEADLINE:?}"
        );
    };

    // A keyboard is a seat object a client makes after the window: a key delivered before
    // wev has one is a key dropped at the protocol, not a key the seat got wrong.
    let ready = Instant::now() + DEADLINE;
    loop {
        server.step(Duration::from_millis(2));
        let has_keymap = std::fs::read(&log)
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains("keymap:"));
        if has_keymap {
            break;
        }
        assert!(
            Instant::now() < ready,
            "wev received no keymap within {DEADLINE:?}"
        );
    }

    // Shift+a, then the shift let go of first, then `a` on its own. The letter's release
    // names no modifier, which is the whole of the sequence.
    window.queue_key(key("A", KeyState::Down, Modifiers::SHIFT));
    server.step(Duration::from_millis(2));
    window.queue_key(key("a", KeyState::Up, Modifiers::empty()));
    server.step(Duration::from_millis(2));
    window.queue_key(key("a", KeyState::Down, Modifiers::empty()));
    server.step(Duration::from_millis(2));

    // Shift down, `A` down, `a` up, and then the `a` on its own — five events with the
    // shift let go of, four without. The last one is the one that says whether the Shift
    // outlived its chord, so it is the one waited for.
    let observed = Instant::now() + DEADLINE;
    let events = loop {
        let events = events_of(&log);
        if events.len() >= 4 && matches!(events.last(), Some((true, 65 | 97))) {
            break events;
        }
        assert!(
            Instant::now() < observed,
            "wev printed {} key events within {DEADLINE:?}: {events:?}",
            events.len()
        );
        server.step(Duration::from_millis(2));
        std::thread::sleep(Duration::from_millis(5));
    };

    assert_eq!(
        events.last(),
        Some(&(true, 'a' as u32)),
        "`a` after a shift let go of first reached wev as {:?}; the keys it saw were {events:?}",
        events.last()
    );
}

/// The events in the log right now, for the failure path.
fn events_of(log: &std::path::Path) -> Vec<(bool, u32)> {
    match std::fs::read(log) {
        Ok(bytes) => seen(&String::from_utf8_lossy(&bytes)),
        Err(_) => Vec::new(),
    }
}
