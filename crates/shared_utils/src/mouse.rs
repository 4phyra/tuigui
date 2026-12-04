//! A mouse report, in the pane's two units.
//!
//! A terminal reports the pointer in cells or in pixels, depending on the encoding it was asked
//! for, and the report itself cannot say which: SGR 1006 and SGR 1016 put the same shape on the
//! wire. The side that asked for the encoding says it here, once, and the halves that read a
//! report — the pane's grid and a window's picture — convert in one direction each.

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
/// A grid of no cells would be a division by zero rather than a size, so the count is at least
/// one and the cell at least one pixel.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn cell_size(winsize: Winsize) -> (u32, u32) {
    (
        (u32::from(winsize.ws_xpixel) / u32::from(winsize.ws_col).max(1)).max(1),
        (u32::from(winsize.ws_ypixel) / u32::from(winsize.ws_row).max(1)).max(1),
    )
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
    MouseEvent {
        column: (u32::from(mouse.column) * cell_width) as u16,
        row: (u32::from(mouse.row) * cell_height) as u16,
        ..mouse
    }
}
