//! The pane the client draws.
//!
//! ```text
//!   widget.rs          this: the terminals a frame is drawn on, and the session it draws
//!   widget/dock.rs     the three rows that start a session and switch screens
//!   widget/stage.rs    the program running: its windows, and the screen up
//!   session.rs         what a frame is: the screen, the dock, and the input that moves them
//! ```
//!
//! The session knows which screen it is on; the terminals are here, because a screen is a device
//! and only the half holding the writer can cross between them. A frame is drawn by asking this
//! to draw, and it decides which of the two the frame lands on.

pub(crate) mod dock;
pub(crate) mod stage;

pub use crate::session::Session;
pub use dock::HEIGHT as DOCK_HEIGHT;
pub use stage::{Page, Stage, RING_BUF_CAPACITY};

use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::session::SessionProps;

/// The pane: the session, and the two terminals it is drawn on.
///
/// Two terminals, because a `Terminal`'s viewport is fixed when it is built and the two screens
/// want different answers: the logs screen wants three rows anchored under the cursor, where lines
/// printed above them scroll into the terminal's own history, and the stream wants the whole
/// screen with a window on it.
///
/// Each backend gets this process's own stdout, and they never draw at the same time — a frame
/// picks one — so there is nothing for them to interleave and nothing to share: one writer, two
/// handles to it, one of them writing at any given moment.
pub struct MainWidget {
    /// What is being drawn: the screen, the dock, and the windows behind them.
    session: Session,
    /// The logs screen: three rows at the cursor, and the terminal's own history above them.
    primary: Terminal<crate::tracking::Tracking>,
    /// The stream: the alternate screen, with the program's window on it.
    secondary: Terminal<crate::tracking::Tracking>,
    /// Whether the previous frame was drawn on the alternate screen.
    ///
    /// Kept because entering and leaving are transitions of the terminal device rather than of a
    /// frame: the crossing happens once, on the frame the screen changes.
    was_alternate: bool,
    /// The area the last frame drew into.
    ///
    /// Kept because an event arrives between frames, and a press is aimed at a cell: the area is
    /// the one the frame the user is looking at was drawn in, and nothing outside `draw` can ask
    /// for it. On the inline screen it is three rows at the cursor, which the terminal decides.
    area: Rect,
    /// When the previous frame was drawn, which is what paces anything animated.
    ///
    /// Here because this is the only call that makes a frame, and how long one took is a fact
    /// nothing below can measure.
    last: std::time::Instant,
    /// Where a frame's worth of the program's words is collected.
    ///
    /// Sized to the ring that fills it, so a frame that drains a full ring does not grow it, and
    /// emptied rather than freed between frames so a chatty program allocates it once.
    program_stdout: Vec<u8>,
    /// The toast overlay for `log` records.
    notifications: crate::notifications::Notifications,
    /// The switches that change how this pane draws.
    ///
    /// Shared with the client, which is a `'static` future holding the same switches: one copy,
    /// made where the command line was read, and `Arc` so nothing can edit it afterwards.
    debug: std::sync::Arc<crate::DebugOptions>,
}

impl MainWidget {
    /// The pane, over a session, with both terminals built where the writer is.
    ///
    /// Built before the input thread exists, and that order is not cosmetic: `Viewport::Inline`
    /// asks the terminal where the cursor is, and crossterm reads that answer off stdin itself. A
    /// reader holding stdin would take the reply.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new(
        session: Session,
        debug: std::sync::Arc<crate::DebugOptions>,
    ) -> std::io::Result<Self> {
        Ok(Self {
            session,
            primary: Terminal::with_options(
                crate::tracking::Tracking::new(ratatui::backend::CrosstermBackend::new(
                    std::io::stdout(),
                ))?,
                ratatui::TerminalOptions {
                    viewport: ratatui::Viewport::Inline(DOCK_HEIGHT),
                },
            )?,
            secondary: Terminal::new(crate::tracking::Tracking::new(
                ratatui::backend::CrosstermBackend::new(std::io::stdout()),
            )?)?,
            was_alternate: false,
            area: Rect::ZERO,
            last: std::time::Instant::now(),
            program_stdout: Vec::with_capacity(RING_BUF_CAPACITY),
            notifications: crate::notifications::Notifications::new(),
            debug,
        })
    }

    /// Offer one event to the pane, and answer whether a frame is owed.
    ///
    /// The dock's rows are the bottom three of the area the frame drew, and the events that move
    /// them are the pointer's: a press is aimed at a cell, so the area has to be the one the user
    /// is looking at rather than the whole terminal.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn handle_event(&mut self, event: &termina::Event) -> std::io::Result<bool> {
        let winsize = rustix::termios::tcgetwinsize(std::io::stdin())?;
        let dock_area = Rect {
            y: self.area.bottom() - DOCK_HEIGHT,
            height: DOCK_HEIGHT,
            ..self.area
        };
        Ok(self.session.handle_event(event, winsize, dock_area))
    }

    /// Whether something on the pane is still moving, so the next frame is already owed.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn is_animating(&self) -> bool {
        self.session.is_animating() || self.notifications.is_animating()
    }

    /// Do a turn of the pane: a window changed, and the root is told the pane's size.
    ///
    /// One call, because the wait and the work cannot be held at once: what the wait answers borrows
    /// the stack it changes, so the borrow has to end between the two.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn step(&mut self) {
        let winsize = rustix::termios::tcgetwinsize(std::io::stdin())
            .expect("the terminal must report its own size");
        self.session.step(winsize).await;
    }

    /// The program's window is up, and its output has somewhere to go.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn from_any_to_windows(
        &mut self,
        root: compositor::CompositableWindow,
        stdout: std::io::PipeReader,
    ) {
        self.session.from_any_to_windows(
            root,
            stdout,
            compositor::Options {
                display_pointer: self.debug.pointer,
            },
        );
    }

    /// Whether the session is over.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn done(&self) -> bool {
        self.session.done()
    }

    /// The program is over, however it ended.
    ///
    /// The frame that crosses back to the terminal's own screen is still owed: the
    /// alternate screen is this side's, and leaving it is a draw, not a drop. Called
    /// from the arm that saw the program end, because the future that would have
    /// drawn the next frame is the one that just finished.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn finish(&mut self) {
        if let Ok(stage) = &mut self.session.stage.0 {
            stage.from_any_to_exiting();
        }
    }

    /// One frame: the screen the session is on, and the program's words where they belong.
    ///
    /// The span is here and not around the caller: this is the one call that knows what a frame is
    /// made of, so this is where the profiler's timeline should be divided.
    #[cfg_attr(feature = "tracy", tracing::instrument(name = "frame", skip_all))]
    pub fn render(&mut self) -> Result<(), crate::Error> {
        // The frame's own length, which is what paces anything animated. Capped at one frame,
        // because the gap since the last draw is not always a frame's worth: a pane that sat idle
        // waits for its indicator tick, and the frame that follows would otherwise be handed the
        // whole quiet quarter of a second — several steps of a move at once, which is a jump at the
        // start followed by a crawl.
        let elapsed = std::mem::replace(&mut self.last, std::time::Instant::now()).elapsed();
        let delta = elapsed.as_secs_f32().min(crate::FRAME.as_secs_f32());
        self.notifications.tick(crate::FRAME);

        // The screen is the session's to name and the terminals are this side's, so the crossing
        // happens here: two modes, set once and never toggled per frame, because both belong to
        // the terminal device rather than to a screen.
        match (self.session.is_alternate(), self.was_alternate) {
            (true, false) => {
                // The order is the whole of this crossing. Entering the screen puts the
                // terminal's keyboard modes back — a push before it is gone — and the mouse
                // capture asks for the SGR cell encoding, which a terminal keeps over anything
                // asked for earlier. So both modes that have to win are asked for after both:
                // the pixel encoding (1016), and the keyboard protocol's event types (flags
                // 1|2|4|8), which is the only thing that lets a held key say it was let go of.
                crossterm::execute!(
                    self.secondary.backend_mut(),
                    crossterm::terminal::EnterAlternateScreen
                )?;
                // Asked for only when the switch allows it: a captured mouse is a mouse the
                // terminal no longer uses for its own scrolling, so it is something this side
                // can be told not to take.
                if !self.debug.no_mouse {
                    crossterm::execute!(
                        self.secondary.backend_mut(),
                        crossterm::event::EnableMouseCapture
                    )?;
                    if shared_utils::inputs::pixel_reports() {
                        crossterm::execute!(
                            self.secondary.backend_mut(),
                            crossterm::style::Print("\x1b[?1016h")
                        )?;
                    }
                }
                if shared_utils::inputs::reports_releases() {
                    crossterm::execute!(
                        self.secondary.backend_mut(),
                        crossterm::style::Print("\x1b[>15u")
                    )?;
                }
                // The terminal diffs against the buffer it drew last, and that buffer belongs to
                // the screen it drew on. Coming back to the alternate screen whose contents were
                // dropped by the crossing makes that diff a lie, so the back buffer is discarded
                // and the whole screen drawn again.
                //
                // `resize` and not `clear`: the two do the same work for a fullscreen viewport —
                // clear it all, reset the back buffer — and only `clear` reads the cursor back to
                // restore it, which cannot be answered here. This process's stdin is the reader
                // thread's.
                self.secondary.resize(self.secondary.size()?.into())?;
                self.was_alternate = true;
            }
            (false, true) => {
                crossterm::execute!(
                    self.secondary.backend_mut(),
                    crossterm::terminal::LeaveAlternateScreen,
                    crossterm::event::DisableMouseCapture
                )?;
                self.was_alternate = false;
            }
            // The same screen as the last frame: no crossing, because the device is already there.
            _ => {}
        }

        // The program's words while the window was up were held, and this is where they are
        // released: the screen they were written on is the one that is up again, and the client's
        // own printing is the only thing that may move it.
        self.print_program_stdout()?;

        let terminal = match self.was_alternate {
            true => &mut self.secondary,
            false => &mut self.primary,
        };
        // `draw` is where an inline viewport asks the terminal for its cursor, every frame:
        // `Terminal::draw` calls `autoresize`, `autoresize` calls `resize` when the size moved,
        // and `resize` measures the viewport with `compute_inline_size`, whose first act is
        // `backend.get_cursor_position()`. That reply comes over stdin, where this process's own
        // reader is waiting, so it is lost and the call fails after two seconds. The location is
        // attached here because this is the call that asked.
        terminal.draw(|frame| {
            let area = frame.area();
            frame.render_stateful_widget(
                &mut self.session,
                area,
                &mut SessionProps {
                    delta,
                    program_stdout: &mut self.program_stdout,
                },
            );
            self.notifications.render(frame, area);
        })?;
        // Trace, not info: this is one line per draw, and a pane that is animating draws
        // hundreds of times a second — at info it filled a 4 GB log file in minutes, on the
        // thread that also has to feed the pane.
        log::trace!("render: the frame is drawn");
        // A draw that failed inside the widget could not say so: `render` returns nothing, so the
        // stage keeps the failure and this is where it becomes the caller's. Without this the
        // frame would report success for a pane that was half drawn, and the loop would keep
        // turning on a session that is already broken.
        if let Err(message) = &self.session.stage.0 {
            return Err(crate::error::InternalError::Stage(message.clone()))?;
        }
        self.area = match self.was_alternate {
            true => self.secondary.size()?.into(),
            false => {
                let area = self.primary.size()?;
                Rect::new(
                    0,
                    area.height.saturating_sub(DOCK_HEIGHT),
                    area.width,
                    DOCK_HEIGHT,
                )
            }
        };

        // After the draw, because only the logs screen fills this — the stream keeps the ring from
        // filling instead of printing it.
        self.print_program_stdout()?;
        Ok(())
    }

    /// Put whatever the program said on the terminal's own screen, above the pane.
    ///
    /// Above and not in the pane, because the pane the inline terminal draws is its visible rows
    /// and its own top row *is* the cursor row: a line written inside it would be painted over by
    /// the next frame, which is exactly the output a user wants to keep reading.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn print_program_stdout(&mut self) -> std::result::Result<(), crate::Error> {
        if self.program_stdout.is_empty() {
            return Ok(());
        }
        // A line each: the thread that reads the pipe puts the terminator back on every line it
        // takes off, so the ring's bytes are newline-separated throughout and `lines` is exactly
        // what the program printed.
        let text = String::from_utf8_lossy(&self.program_stdout);
        let lines: Vec<&str> = text.lines().collect();
        // The call that asks the terminal where the cursor is, and therefore the call whose
        // failure a reader most needs located: `insert_before` keeps an inline viewport in
        // place by reading the cursor, and the answer comes over stdin where this process's own
        // reader is waiting. `at` puts this line in the report instead of leaving the terminal's
        // sentence to speak for itself.
        self.primary.insert_before(lines.len() as u16, |buf| {
            for (row, line) in lines.iter().enumerate() {
                buf.set_string(0, row as u16, line, ratatui::style::Style::new());
            }
        })?;
        // Emptied, not freed: a program that prints every frame allocates this buffer once for the
        // whole run rather than once per frame.
        self.program_stdout.clear();
        Ok(())
    }
}
