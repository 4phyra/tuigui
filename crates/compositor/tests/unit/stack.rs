//! The stack as numbers: every window carries its place in it.
//!
//! The rank is what the servant sends with every frame and what the pane turns into kitty's
//! z-index, so a stack that is not numbered is a stack the terminal draws in the order the
//! pictures happened to arrive.

use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// A window with its channels and a size of its own.
fn window(committed: (u32, u32)) -> CompositableWindow {
    let (set_size, _) = flume::unbounded();
    let (input, _) = flume::unbounded();
    let (close, _) = flume::unbounded();
    let (_children, new_children) = flume::unbounded();
    let (_popups, new_popups) = flume::unbounded();
    CompositableWindow {
        set_size,
        size: Arc::new(Mutex::new(committed)),
        title: Arc::new(Mutex::new(String::new())),
        is_popup: false,
        offset_px: None,
        input,
        new_children,
        new_popups,
        close,
        rank: Arc::new(AtomicU32::new(0)),
        render: Box::new(|_, _, _| {}),
    }
}

/// A terminal of 80x24 cells, each 10x20 pixels.
fn winsize() -> rustix::termios::Winsize {
    rustix::termios::Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 800,
        ws_ypixel: 480,
    }
}

/// The ranks of the stack, bottom first.
fn ranks(compositor: &Compositor) -> Vec<u32> {
    compositor
        .windows
        .iter()
        .flatten()
        .map(|entry| entry.window.rank.load(Ordering::Relaxed))
        .collect()
}

/// The windows are numbered in stack order, and a window leaving renumbers the rest.
///
/// Without this the ranks stay 0, every frame says `z: 0`, and kitty has no order to draw in
/// but the order the pictures arrived — which is which window redrew last, not which is on top.
#[test]
fn the_stack_is_numbered_bottom_first() {
    let root = window((800, 480));
    let mut compositor = Compositor::new(
        root,
        Options {
            display_pointer: false,
        },
    );
    // Each window is its own group: a child of the root goes beside it, and a window's own
    // child goes above its group.
    compositor.add_window(0, window((400, 300)), winsize());
    compositor.add_window(0, window((400, 300)), winsize());
    compositor.rerank();

    assert_eq!(ranks(&compositor), [0, 1, 2], "bottom first, each one above the last");

    compositor.remove(1, 0);
    compositor.rerank();

    assert_eq!(ranks(&compositor), [0, 1], "the window that left takes its number with it");
}
