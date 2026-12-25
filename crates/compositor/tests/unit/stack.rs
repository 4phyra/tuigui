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
    let (force_redraw, _) = flume::unbounded();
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
        force_redraw,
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

/// Only the root may sit at the pane's origin: a second window there draws over the root's
/// anchor cells, and the scan then finds the root at the window's corner, so the picture
/// behind is placed there.
#[test]
fn a_window_other_than_the_root_is_off_the_origin() {
    let root = window((800, 480));
    let mut compositor = Compositor::new(
        root,
        Options {
            display_pointer: false,
        },
    );
    compositor.pane = Rect::new(0, 0, 80, 24);

    // A child as big as the pane centres on its origin.
    compositor.add_window(0, window((800, 480)), winsize());
    let child = compositor.windows[1][0].state.area;
    assert!(
        child.x >= 2 && child.y >= 2,
        "the child shares the root's first cell: {child:?}"
    );

    // A popup that asked for no offset sits at its parent's corner, which is the origin here.
    let mut popup = window((100, 40));
    popup.is_popup = true;
    compositor.add_popup(0, 0, popup, winsize());
    let menu = compositor.windows[0][1].state.area;
    assert!(
        menu.x >= 2 && menu.y >= 2,
        "the menu shares the root's first cell: {menu:?}"
    );

    // A popup inside that menu must not sit on the menu's own anchor cell either.
    let mut nested = window((100, 40));
    nested.is_popup = true;
    compositor.add_popup(0, 1, nested, winsize());
    let submenu = compositor.windows[0][2].state.area;
    assert!(
        submenu.x >= menu.x + 2 && submenu.y >= menu.y + 2,
        "the submenu shares its parent's first cell: {submenu:?} over {menu:?}"
    );
}
