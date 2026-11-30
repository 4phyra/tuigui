//! A window with its chrome: the window's own cells, and the frame around it.
//! The root has no frame — it is the pane, not a window over anything.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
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

/// One cell of the terminal, in pixels: the whole grid divided out.
///
/// A window is laid out in cells and its program draws in pixels, so this is the
/// conversion between the two, and the terminal's own report is the only place it
/// comes from. A grid of no cells would be a division by zero rather than a size.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn cell_size(winsize: rustix::termios::Winsize) -> (u32, u32) {
    (
        (u32::from(winsize.ws_xpixel) / u32::from(winsize.ws_col).max(1)).max(1),
        (u32::from(winsize.ws_ypixel) / u32::from(winsize.ws_row).max(1)).max(1),
    )
}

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
    /// offset, and only the compositor, which walks the two together, can say what it is.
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
                match frame.handle_mouse(&self.window, &mut self.state, mouse, pane, area)? {
                    Some(mouse) => mouse,
                    None => return Ok(None),
                }
            }
            None => mouse,
        };
        if !area.contains(Position::new(mouse.column, mouse.row)) {
            return Ok(Some(mouse));
        }
        // The pane reports the pointer in cells of itself; what the program is told is the pixel
        // inside its own picture, which is where the user aimed. One cell is not one pixel, so the
        // offset is multiplied by the cell before it is sent — a pointer sent in cells lands in the
        // window's top-left corner and never reaches the widget the user aimed at.
        let (cell_width, cell_height) = cell_size(winsize);
        // `contains` above is what makes these offsets non-negative; saturating rather than
        // subtracting because a placement this side got wrong would otherwise wrap to the far end
        // of the picture instead of its corner.
        let at = (
            f64::from(mouse.column.saturating_sub(area.x)) * f64::from(cell_width),
            f64::from(mouse.row.saturating_sub(area.y)) * f64::from(cell_height),
        );
        let _ = self.window.input.send(termina::Event::Mouse(MouseEvent {
            column: at.0 as u16,
            row: at.1 as u16,
            ..mouse
        }));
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
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::sync::{Arc, Mutex};

    /// A window whose program draws at `committed` and whose size asks nobody answers.
    fn window(committed: (u32, u32)) -> (CompositableWindow, flume::Receiver<(u32, u32)>) {
        let (set_size, asked) = flume::unbounded();
        let (input, _) = flume::unbounded();
        let (close, _) = flume::unbounded();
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
            rank: Arc::new(AtomicU32::new(0)),
            render: Box::new(|_, _, _| {}),
        };
        (window, asked)
    }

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
    /// The ask is a configure: the program stops, lays itself out again and commits. A client
    /// with its own scale never commits at the size it was asked for, so comparing the answer
    /// with the ask makes every turn ask again — a program that never finishes one frame.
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

    /// A box that changes is asked for again, once.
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
}
