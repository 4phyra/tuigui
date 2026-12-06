//! The session this client composites, and how its pictures leave.
//!
//! The compositor places windows and hands them events; it does not know what a
//! frame becomes. This is the half that does: the session the program runs in —
//! one per platform — and the link its pictures are written to.
//!
//! The session is a type alias rather than a parameter because this client has
//! exactly one on any given machine. The choice lives here, so nothing above has
//! to be written again for a second one.

#[cfg(target_os = "linux")]
pub mod wayland;

#[cfg(feature = "test-windowing")]
#[path = "../tests/unit/testing_windowing.rs"]
pub mod testing;

/// The session a program on this machine runs in.
///
/// Under `test-windowing` the scripted session stands in for the real one, which is the only
/// reason the client's session loop can run without a compositor underneath it.
#[cfg(feature = "test-windowing")]
pub type PlatformWindowing = testing::TestingWindowing;
#[cfg(all(target_os = "linux", not(feature = "test-windowing")))]
pub type PlatformWindowing = wayland::WaylandServer;

/// What a session is started with: the output's resolution, the size a window is drawn at before
/// its program has committed anything, the scale it advertises, and whether to carry X11.
///
/// Re-exported rather than named by each caller, because the one caller that builds a session
/// ([`crate::client`]) should not have to know which backend answered the question.
pub use self::wayland::Options;

#[cfg(target_os = "linux")]
pub mod event_map;

/// The window session as a whole: what a program runs in.
///
/// A server owns one session: it starts the program, steps it forward, and offers the window the
/// program drew. The holder works through this trait, so a backend with no real program behind it —
/// a dummy one that only draws — is as good a session as a wayland one.
pub trait WindowingServer {
    /// Start the session's program, and hand back what it says.
    ///
    /// A session whose program is not its own to start — a dummy's, or one attached to a session
    /// already running — starts nothing and gives back nothing.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn spawn(
        &mut self,
        _command: std::process::Command,
    ) -> std::io::Result<Option<std::io::PipeReader>> {
        Ok(None)
    }

    /// The program's own output pipe, taken once.
    ///
    /// Taking it is what makes the pipe one reader's: whoever takes it drains the program's words,
    /// and the session keeps no copy of what a program said.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn take_stdout(&mut self) -> Option<std::io::PipeReader> {
        None
    }

    /// One turn of the session: accept what arrived, dispatch what the program did, and flush back
    /// down the sockets. A dummy session moves forward by being drawn instead, so its turn is
    /// nothing.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn advance(&mut self, _timeout: std::time::Duration) {}

    /// Whether the session's program is still running: the fact that ends a session.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn is_running(&self) -> bool {
        true
    }
}

/// One admitted window: what it draws, where it sits, and what may be pushed into it.
///
/// The compositor holds it weakly, so a window that is over is one that fails to upgrade.
///
/// `async_trait` rather than the language's own `async fn`: an async method takes a trait out of
/// `dyn` compatibility, and the compositor holds its windows as `Box<dyn Compositable>`. The macro
/// desugars each such method into a future the vtable can point at.
#[async_trait::async_trait]
pub trait Compositable: Send + Sync {
    /// Queue one key event for delivery to this window.
    ///
    /// Keys and pointer events arrive through separate methods because UI Events keeps them apart,
    /// and a seat depends on it: a modified key is a sequence of key events that only means
    /// something in order, while a pointer event carries a whole state and must not be interleaved
    /// into that sequence.
    ///
    /// A window the session has let go takes the event with it: the end is reported by
    /// [`Compositable::wait_exit`], and a late key is not a failure to raise.
    fn key_input(&self, event: termina::event::KeyEvent);

    /// Queue one pointer event for delivery to this window.
    ///
    /// The report is the pane's, in whichever unit the terminal was asked for, and `winsize` is
    /// what the window's own grid is measured in: the conversion to the pixels the seat takes is
    /// this side's, done against the size the caller read.
    fn pointer_input(&self, event: termina::event::MouseEvent, winsize: rustix::termios::Winsize);

    /// Take the window's next picture, ready to be encoded.
    ///
    /// Async, and it answers when there is something to send: with nothing drawn it waits for
    /// the client's next commit instead of answering "nothing yet", which is what makes the
    /// caller's frame clock the client's own. `None` is a window the session has let go.
    async fn capture(&self) -> Option<wire::Frame>;

    /// How big this window is, in pixels: what its program last committed.
    ///
    /// `None` is a window the session has let go.
    fn size_px(&self) -> Option<(u32, u32)>;

    /// How big this window is, in cells: the unit the pane lays out in.
    ///
    /// Derived from [`Compositable::size_px`] through the same conversion the ask uses, so a
    /// program that followed a configure exactly answers with the box it was given.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn size_cells(&self, winsize: rustix::termios::Winsize) -> Option<(u16, u16)> {
        self.size_px()
            .map(|pixels| compositor::widgets::cells(pixels, winsize))
    }

    /// Ask this window to draw at `size` pixels instead of its current one.
    ///
    /// The client decides whether to follow: its next commit is the answer.
    fn set_size(&self, size: (u32, u32));

    /// Whether this window is a popup: a menu, a tooltip, a dropdown.
    ///
    /// The distinction that decides whether it can be resized at all, because a popup's size is its
    /// client's positioner's rather than this side's.
    fn is_popup(&self) -> bool;

    /// Where this window sits inside the one that opened it, in that parent's pixels.
    ///
    /// `None` means the window was not placed by its own client, which is every window the
    /// compositor puts somewhere: a toplevel asks to be placed rather than saying where.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn offset_px(&self) -> Option<(i32, i32)> {
        None
    }

    /// What the program calls this window: the title it set, or the name it goes by.
    ///
    /// `None` is a window the session has let go.
    fn title(&self) -> Option<String>;

    /// The windows this one's program opens from now on.
    ///
    /// A wait, because a program opens a window when it has something to show, which is not on any
    /// clock this side keeps. `None` is that program being over: there is nothing more to wait for,
    /// and a window that will never open another is not an error to report.
    async fn recv_new_child(&self) -> Option<Box<dyn Compositable>>;

    /// The menus this one's program places inside it from now on.
    async fn recv_new_popup(&self) -> Option<Box<dyn Compositable>>;

    /// Ask the program to close this window.
    ///
    /// A request and not a verdict: the client is told and decides, which is why the window may
    /// still be there afterwards.
    fn terminate(&self);

    /// Resolves when this window is over.
    ///
    /// The end as a signal rather than as a failed call: the servant ends on it and sends
    /// `CloseWindow`, and a method that finds the window gone is the fallback for a turn that
    /// lost the race, not the mechanism.
    async fn wait_exit(&self);
}

