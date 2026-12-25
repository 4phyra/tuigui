use super::*;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

/// A window whose program draws at `committed`, and the channel its size asks arrive on.
///
/// The asks are the thing under test, so the receiver comes back rather than being read here:
/// what a window was asked for is the window's answer to its box, and a test that took the
/// asks itself could not tell one per turn from one per box.
fn window(committed: (u32, u32)) -> (CompositableWindow, flume::Receiver<(u32, u32)>) {
    let (set_size, asked) = flume::unbounded();
    let (input, _) = flume::unbounded();
    let (close, _) = flume::unbounded();
    let (force_redraw, _) = flume::unbounded();
    let (_children, new_children) = flume::unbounded();
    let (_popups, new_popups) = flume::unbounded();
    let window = CompositableWindow {
        set_size,
        size: Arc::new(Mutex::new(committed)),
        title: Arc::new(Mutex::new(String::new())),
        is_popup: false,
        offset_px: None,
        input,
        new_children,
        new_popups,
        close,
        force_redraw,
        rank: Arc::new(AtomicU32::new(0)),
        render: Box::new(|_, _, _| {}),
    };
    (window, asked)
}

/// A terminal of 80x24 cells, each 10x20 pixels, so a box of cells has an exact size in
/// pixels and the two round-trip without rounding.
fn winsize() -> rustix::termios::Winsize {
    rustix::termios::Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 800,
        ws_ypixel: 480,
    }
}

/// A program that draws at a size of its own is asked once, not once per turn.
///
/// The ask is a configure: the program stops, lays itself out again and commits. A client with
/// its own scale never commits at the size it was asked for — Obsidian was seen committing
/// 2182x2150 while being asked for 1375x1272 — so comparing the answer with the ask makes every
/// turn ask again, and the program never finishes one frame.
#[test]
fn a_window_is_asked_once_per_size_even_when_the_program_never_agrees() {
    let (window, asked) = window((2182, 2150));
    let mut window = DecoratedWindow::new(
        window,
        None,
        WindowState {
            area: Rect::new(0, 0, 20, 10),
        },
    );

    for _ in 0..100 {
        window.maybe_set_size(winsize());
    }

    let asks: Vec<(u32, u32)> = asked.try_iter().collect();
    assert_eq!(
        asks,
        [(200, 200)],
        "one ask for the box, however often the turn comes round"
    );
}

/// A box that changes is asked for again, once per distinct size.
#[test]
fn a_resized_window_is_asked_for_its_new_size() {
    let (window, asked) = window((2182, 2150));
    let mut window = DecoratedWindow::new(
        window,
        None,
        WindowState {
            area: Rect::new(0, 0, 20, 10),
        },
    );

    window.maybe_set_size(winsize());
    window.state.area = Rect::new(0, 0, 30, 10);
    window.maybe_set_size(winsize());
    window.maybe_set_size(winsize());

    let asks: Vec<(u32, u32)> = asked.try_iter().collect();
    assert_eq!(asks, [(200, 200), (300, 200)], "one ask per distinct box");
}

/// A program that already draws at its box is asked nothing.
#[test]
fn an_agreeing_window_is_not_asked() {
    let (window, asked) = window((200, 200));
    let mut window = DecoratedWindow::new(
        window,
        None,
        WindowState {
            area: Rect::new(0, 0, 20, 10),
        },
    );

    window.maybe_set_size(winsize());

    assert!(
        asked.try_iter().next().is_none(),
        "the box and the picture agree, so there is nothing to ask for"
    );
}
