//! What the terminal said it can report, and what that makes of a report.
//!
//! Two questions are asked of the terminal before the first event, and both answers are one fact
//! for the whole session: whether the mouse arrives in pixels rather than cells, and whether a
//! key's release arrives as its own event. They are kept here rather than carried through the
//! call chain, because the terminal's mode is the terminal's, not a window's.
//!
//! # The mouse
//!
//! A terminal reports the pointer in cells or in pixels, depending on the encoding it was asked
//! for, and the report itself cannot say which: SGR 1006 and SGR 1016 put the same shape on the
//! wire. The side that asked says it here, once, and the halves that read a report — the pane's
//! grid and a window's picture — convert in one direction each.
//!
//! # Keys
//!
//! A terminal asked for the kitty keyboard protocol's event types says a press, a repeat and a
//! release as three events. One that does not know the protocol, or was never asked, says a
//! press and nothing else: a key held down and a key let go look exactly alike, and the side
//! that has to guess which is which needs to know whether it must guess at all.

use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::layout::Position;
use rustix::termios::Winsize;
use termina::event::MouseEvent;

/// Whether the terminal said it can report the mouse in pixels (DECSET 1016).
///
/// Written by the side that asked and read by every side that converts: a report's numbers mean
/// one thing or the other, and the answer has to be one fact rather than a per-event guess.
static PIXEL_REPORTS: AtomicBool = AtomicBool::new(false);

/// Say whether mouse reports arrive in pixels, once the terminal has answered.
pub fn set_pixel_reports(enabled: bool) {
    PIXEL_REPORTS.store(enabled, Ordering::Relaxed);
}

/// Whether mouse reports arrive in pixels rather than in cells.
pub fn pixel_reports() -> bool {
    PIXEL_REPORTS.load(Ordering::Relaxed)
}

/// One cell of the terminal, in pixels: the whole grid divided out.
///
/// Terminals often leave `ws_xpixel`/`ws_ypixel` zero: those fields are a property of the
/// graphics layer, not the tty. A missing side falls back to a typical cell size
/// instead of one pixel, which would size the whole session to a few hundred pixels.
///
/// A grid of no cells would be a division by zero rather than a size, so the count is at least
/// one and the cell at least one pixel.
const DEFAULT_CELL_WIDTH: u32 = 12;
const DEFAULT_CELL_HEIGHT: u32 = 26;

#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn cell_size(winsize: Winsize) -> (u32, u32) {
    let cols = u32::from(winsize.ws_col).max(1);
    let rows = u32::from(winsize.ws_row).max(1);
    let width = u32::from(winsize.ws_xpixel);
    let height = u32::from(winsize.ws_ypixel);
    let cell_width = if width == 0 {
        DEFAULT_CELL_WIDTH
    } else {
        (width / cols).max(1)
    };
    let cell_height = if height == 0 {
        DEFAULT_CELL_HEIGHT
    } else {
        (height / rows).max(1)
    };
    (cell_width, cell_height)
}

/// The cell a report names: where the pointer is on the pane's grid.
///
/// A terminal reporting cells already said it. One reporting pixels named a place inside a cell,
/// and the division floors it into the cell it fell in — the cell the terminal would have named
/// had it been reporting cells.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn to_position(mouse: MouseEvent, winsize: Winsize) -> Position {
    if !pixel_reports() {
        return Position::new(mouse.column, mouse.row);
    }
    let (cell_width, cell_height) = cell_size(winsize);
    Position::new(
        (u32::from(mouse.column) / cell_width) as u16,
        (u32::from(mouse.row) / cell_height) as u16,
    )
}

/// The same report in pixels of the window's picture.
///
/// A terminal reporting cells said which one the press was made on, and a picture is drawn in
/// pixels, so the cell is multiplied by its size. A terminal reporting pixels already said the
/// place: multiplying that would aim the press a screen away, so the report is handed back.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn to_pixels(mouse: MouseEvent, winsize: Winsize) -> MouseEvent {
    if pixel_reports() {
        return mouse;
    }
    let (cell_width, cell_height) = cell_size(winsize);
    // TODO: without pixel mouse reports the cell lands one cell up-left; the
    // pointer has to be moved down-right to hit what is under it. Shift for
    // now; this needs a proper fix in the cell-to-pixel mapping.
    MouseEvent {
        column: ((u32::from(mouse.column) + 1) * cell_width) as u16,
        row: ((u32::from(mouse.row) + 1) * cell_height) as u16,
        ..mouse
    }
}

/// Whether the terminal says a release, having been asked for the keyboard protocol's event types.
static REPORTS_RELEASES: AtomicBool = AtomicBool::new(false);

/// Say whether key releases arrive as their own events, once the terminal has answered.
pub fn set_reports_releases(enabled: bool) {
    REPORTS_RELEASES.store(enabled, Ordering::Relaxed);
}

/// Whether a key let go of is reported, or has to be inferred from the absence of a repeat.
pub fn reports_releases() -> bool {
    REPORTS_RELEASES.load(Ordering::Relaxed)
}
