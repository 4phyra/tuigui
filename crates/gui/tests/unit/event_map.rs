//! A report is one number pair in one of two units, and the pane converts by what it asked for.

use super::*;
use shared_utils::inputs::to_position;
use termina::event::{Modifiers, MouseButton, MouseEvent, MouseEventKind};

/// The pixel mode is one fact for the process, so the tests that set it take turns.
static MODE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A terminal of 80x24 cells, each 10x20 pixels.
fn winsize() -> rustix::termios::Winsize {
    rustix::termios::Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 800,
        ws_ypixel: 480,
    }
}

fn report(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Moved,
        column,
        row,
        modifiers: Modifiers::empty(),
    }
}

/// A cell report is the position it names, with nothing to divide.
#[test]
fn a_cell_report_is_the_position_it_names() {
    let _mode = MODE.lock().unwrap_or_else(|e| e.into_inner());
    shared_utils::inputs::set_pixel_reports(false);

    let at = to_position(report(9, 4), winsize());

    assert_eq!((at.x, at.y), (9, 4));
}

/// A pixel report names the cell it fell in.
#[test]
fn a_pixel_report_becomes_the_cell_it_fell_in() {
    let _mode = MODE.lock().unwrap_or_else(|e| e.into_inner());
    shared_utils::inputs::set_pixel_reports(true);
    // 10x20 pixels a cell: 105 is the eleventh cell across, 45 the third row down.
    let at = to_position(report(105, 45), winsize());
    shared_utils::inputs::set_pixel_reports(false);

    assert_eq!((at.x, at.y), (10, 2));
}

/// A cell report is counted in pixels, a cell at a time, and keeps what it was made of.
#[test]
fn a_cell_report_becomes_pixels() {
    let _mode = MODE.lock().unwrap_or_else(|e| e.into_inner());
    shared_utils::inputs::set_pixel_reports(false);
    let pressed = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        modifiers: Modifiers::SHIFT,
        ..report(2, 2)
    };

    let pixels = to_pixels(pressed, winsize());

    assert_eq!((pixels.column, pixels.row), (20, 40));
    assert_eq!(pixels.kind, pressed.kind);
    assert_eq!(pixels.modifiers, pressed.modifiers);
}

/// The keyboard protocol's release type is a release, not another press.
///
/// The bytes are what a terminal sends for a printed key with event types reported:
/// `CSI 106;1:3u` is `j` released. The parser is the only thing that can say so, so a parser
/// that read it as a press would leave every key held forever.
#[test]
fn a_key_release_is_read_as_a_release() {
    let mut parser = termina::Parser::default();
    parser.parse(b"\x1b[106;1:3u", true);
    let event = parser.pop().expect("a whole sequence was fed");
    let termina::Event::Key(key) = event else {
        panic!("the sequence is a key event: {event:?}");
    };
    assert_eq!(key.code, termina::event::KeyCode::Char('j'));
    assert_eq!(key.kind, termina::event::KeyEventKind::Release);
}
