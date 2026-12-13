//! A window with its chrome: the window's own cells, and the frame around it.
//! The root has no frame — it is the pane, not a window over anything.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::{Clear, Widget};
use termina::event::MouseEvent;

use super::frame::Frame;
use crate::window::CompositableWindow;

/// The smallest a window may be, in cells.
///
/// Below this the chrome alone would take more room than the window has: the bar needs a row
/// and the ring needs two columns, so a box smaller than this cannot be drawn at all. Also the
/// box a window is minted in, which is how "nobody has sized this window yet" is said: its
/// program's first picture is what replaces it.
pub const MIN: (u16, u16) = (10, 10);

/// Where a window is on the pane, and what its picture measures.
///
/// Both are the compositor's to decide: a window knows where its own program thinks it is, not
/// where the pane put it. The two travel together because they are the same question — the box
/// is what the pane draws, and the picture is the size of what goes in it.
pub struct WindowState {
    /// The window's rectangle on the pane, in cells.
    pub area: Rect,
}

/// One window, as the pane draws it and hands events to it.
pub struct DecoratedWindow {
    /// The window itself, held weakly: the side running the program owns it, and a placement
    /// whose window is gone is one that fails to upgrade rather than something to prune.
    pub window: CompositableWindow,
    pub frame: Option<Frame>,
    /// Where this window sits, which cells are its own.
    pub state: WindowState,
    /// The size this window's program was last asked for, in pixels.
    ///
    /// Kept because the answer is not the ask: a program may draw at a size nobody asked for
    /// — a client with its own scale does exactly that — and comparing the two makes the ask
    /// repeat on every turn, which is a configure per turn and a program that never finishes
    /// laying itself out.
    asked: Option<(u32, u32)>,
}

/// The cell of the terminal and the cell a report names: the pointer arrives in whichever unit
/// the terminal was asked for, so the arithmetic that reads it lives where both halves can see it.
pub use shared_utils::inputs::{cell_size, to_position};

/// A box of cells as pixels: what a program is asked to draw at.
///
/// The other half of [`cells`], and the pair has to round-trip: a box converted to pixels,
/// configured, and read back must give the same box.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn pixels(area: Rect, winsize: rustix::termios::Winsize) -> (u32, u32) {
    let (width, height) = cell_size(winsize);
    (
        u32::from(area.width) * width,
        u32::from(area.height) * height,
    )
}

/// Pixels as a box of cells: what a program's committed size occupies on the pane.
///
/// Rounded to the nearest cell rather than up or down, which is what makes it the inverse of
/// [`pixels`]: a size the program was asked for in whole cells lands back on exactly that many,
/// and only a program that drew something genuinely between two cells moves at all.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn cells(px: (u32, u32), winsize: rustix::termios::Winsize) -> (u16, u16) {
    let (width, height) = cell_size(winsize);
    (
        ((px.0 + width / 2) / width).max(1) as u16,
        ((px.1 + height / 2) / height).max(1) as u16,
    )
}

/// A window's box, clamped to leave the pane's first row and column to the root.
///
/// The root is the pane, and its anchor cells start at the origin. A window's ring is drawn one
/// cell outside its box (`Frame` renders at `area.outer(1, 1)`), so a box at (1, 1) still paints
/// its border over the root's first cell, and the scan then finds the root at the window's
/// corner: the window behind moves. Two cells in keeps both the box and its ring clear.
///
/// TODO: this only defends the origin. Two subwindows that overlap anywhere else still draw
/// their anchor cells over each other, and the one behind is placed at the front one's next
/// surviving cell.
pub fn off_origin(area: Rect) -> Rect {
    Rect {
        x: area.x.max(2),
        y: area.y.max(2),
        ..area
    }
}

impl DecoratedWindow {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new(window: CompositableWindow, frame: Option<Frame>, state: WindowState) -> Self {
        Self {
            window,
            frame,
            state,
            asked: None,
        }
    }

    /// Tell the window's program to draw at the size the window occupies.
    ///
    /// A window is a box of cells on the pane, and its program draws a picture: those two are the
    /// same fact only if someone converts one into the other, which is what this does. Without it a
    /// window keeps drawing at whatever size it chose when it was opened, and the pane stretches
    /// that picture over the box — a window that looks right only if the two sizes happen to agree,
    /// which for the root they do because it is told the pane's own size.
    ///
    /// The root has no chrome, so its box is the pane and it is measured in pixels directly by the
    /// compositor; every other window loses a row to its bar and its ring.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn maybe_set_size(&mut self, winsize: rustix::termios::Winsize) {
        // A popup is sized by its own program's positioner, so there is nothing to ask: the box it
        // is drawn in is the size it said it would be.
        if self.window.is_popup {
            return;
        }
        // Asked only when the box and the picture disagree. A configure is not free on the
        // program's side — it stops, lays itself out again and commits — so asking on every turn is
        // a program that never finishes drawing one frame, which shows as a window that never
        // appears. The size the program reports is what it committed at, so the two agreeing means
        // there is nothing to ask for.
        let size = pixels(self.state.area, winsize);
        let committed = *self.window.size.lock().unwrap_or_else(|e| e.into_inner());
        // Asked only when this size has not been asked for already. The committed size is the
        // program's answer, and a program that draws at a size of its own — one with its own
        // scale, for instance — never matches it; asking again on every turn is a configure per
        // turn, and a configure is a re-layout and a redraw on the program's side.
        if committed == size || self.asked == Some(size) {
            return;
        }
        self.asked = Some(size);
        // A window whose program is over is a window about to be dropped, so a send that fails is
        // that rather than a failure of the pane's.
        let _ = self.window.set_size.send(size);
    }

    /// Offer a mouse event to this window, whose box on the pane is `area`.
    ///
    /// `area` is handed in rather than read from the state, because a popup's state holds only
    /// where it sits *inside* its parent: the pane-wide box is the parent's corner plus that
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        pane: Rect,
        area: Rect,
        winsize: rustix::termios::Winsize,
    ) -> Result<Option<MouseEvent>, crate::Error> {
        // A window without chrome has nothing to hit-test first, so the event goes straight on: a
        // frame that claimed nothing would report the window as having claimed it, and the root —
        // which has none — would then deliver no pointer event at all.
        let mouse = match self.frame.as_mut() {
            Some(frame) => {
                match frame.handle_mouse(
                    &self.window,
                    &mut self.state,
                    mouse,
                    pane,
                    area,
                    winsize,
                )? {
                    Some(mouse) => mouse,
                    None => return Ok(None),
                }
            }
            None => mouse,
        };
        if !area.contains(shared_utils::inputs::to_position(mouse, winsize)) {
            return Ok(Some(mouse));
        }
        // What the program is told is the pointer relative to its own picture. A report in pixels
        // already named the place, so the window's corner is taken off in pixels; a report in cells
        // is the far side's to scale, and only the cell is taken off.
        let (cell_width, cell_height) = cell_size(winsize);
        let (column, row) = if shared_utils::inputs::pixel_reports() {
            (
                mouse
                    .column
                    .saturating_sub((u32::from(area.x) * cell_width) as u16),
                mouse
                    .row
                    .saturating_sub((u32::from(area.y) * cell_height) as u16),
            )
        } else {
            (
                mouse.column.saturating_sub(area.x),
                mouse.row.saturating_sub(area.y),
            )
        };
        // The pointer crosses as UI Events means it: the cell is turned into this window's pixel
        // here, which is the last place that knows both units.
        let mouse = MouseEvent {
            column,
            row,
            ..mouse
        };
        let mouse = crate::event_map::to_pixels(mouse, winsize);
        if let Some(pointer) = crate::event_map::pointer(
            &mouse,
            (f64::from(mouse.column), f64::from(mouse.row)),
        ) {
            let _ = self.window.input.send(crate::window::Input::Pointer(pointer));
        }
        Ok(None)
    }
}

impl Widget for &mut DecoratedWindow {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn render(self, area: Rect, buf: &mut Buffer) {
        Clear.render(area, buf);
        // The window's own cells, which is what the far side scans for: they carry its surface
        // signature, and a window drawn without them is an anchor nothing can be placed on.
        //
        // A call and not a description, because a window is not only cells: the dummy session's
        // windows paint a picture, and only they know how.
        (self.window.render)(area, buf, &mut self.state);
        // Read before the frame is borrowed: the title is the program's fact, and the frame is
        // this side's.
        let title = self
            .window
            .title
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(frame) = self.frame.as_mut() {
            // A popup has no bar: it is a menu its own program drew, and a title strip under it
            // would be this side painting furniture over something the client owns. The ring it
            // keeps, because a popup is still a box on the pane.
            frame.set_title(title);
            frame.render(area, buf);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/decorated_window.rs"]
mod decorated_window;
