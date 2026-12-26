//! wayland: the headless Wayland session an app runs in.
//!
//! The session is a Smithay server this process owns and drives inline: the
//! caller advances it with [`WaylandServer::step`], reads its windows with
//! [`Window::capture`], and pushes inputs through the windows' mailboxes.
//! There is no session thread and no control channel — the server only moves
//! forward when stepped, so whoever owns it owns the loop.
//!
//! The output's resolution is the terminal's, in the logical units a client lays out in:
//! the terminal reports the pane in pixels and the caller divides that by the scale once,
//! at the edge, so everything below speaks the numbers a configure carries. `Options::dpi`
//! is the scale the output advertises, and the physical mode is derived from the logical
//! size by it. Saving bandwidth means downscaling the captured frame somewhere else, not
//! shrinking the session.
//!
//! Linux-only: smithay is this crate's backend, and smithay does not run on
//! macOS. TODO: implement the macOS windowing backend (Quartz/WindowServer;
//! plan in spec/PLATFORMS.md) as a sibling of this crate.
#![cfg(target_os = "linux")]

mod client;
mod error;
mod handlers;
mod state;
mod utils;
mod window;

pub use client::{RootClient, SubClient};
pub use error::{CompError, Result};
// The input vocabulary both halves speak: W3C UI Events as data. Re-exported
// because a caller queues these and never names the crate behind them — and
// because the macOS and Windows backends will take the same two types.
pub use ui_events::keyboard::{Code, Key, KeyState, KeyboardEvent, Modifiers};
pub use ui_events::pointer::{PointerButton, PointerEvent, PointerState, PointerType};
pub use ui_events::ScrollDelta;
pub use window::Window;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_server::{Display, DisplayHandle, ListeningSocket};
use smithay::xwayland::{X11Wm, XWayland, XWaylandEvent};

use crate::state::State;

/// Everything the session needs, passed once, at `WaylandServer::new`.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// The output's resolution in **logical** pixels: the pane's pixels divided by `dpi`.
    ///
    /// This is the number a configure carries and the extent a client lays its interface out
    /// over. The mode advertised on `wl_output` is this multiplied back by `dpi`, which is the
    /// pane's own pixel size.
    pub resolution: (u32, u32),
    /// The size a window is drawn at before its program has committed anything, in pixels.
    ///
    /// Sent as the first configure of every window the compositor places, so a client that
    /// honours it commits at exactly this size and the two never disagree. A window whose
    /// program chose otherwise replaces it on its first commit.
    pub default_window_size: (u32, u32),
    /// The scale the output advertises to its clients: how large a client's
    /// elements look in the pane. A client that honours this draws its content
    /// at this many times the logical size, so the same interface is legible
    /// on a high-density panel rather than half-sized. The resolution does not
    /// change: the output's mode stays what it was and the window still fills
    /// it. What does change is the buffer a client commits, which is its
    /// logical size times this, so the capture scales that back to the output
    /// instead of assuming the two are the same.
    pub dpi: f64,
    /// The refresh rate the output's mode advertises, in frames per second.
    ///
    /// A mode is a size and a rate, and a client that reads the output's mode — a fullscreen
    /// program picking a frame clock, a tool report — reads both back. Nothing here paces
    /// itself by it: the stream is paced by the pane (`Message::Pace`), not by the mode.
    pub refresh_hz: u32,
    /// Whether the terminal reports a key's release as its own event.
    ///
    /// A terminal that was never asked for the keyboard protocol's event types reports a press
    /// and nothing else, so a key let go of has to be inferred from its silence; one that does
    /// report it sends the release, and inferring one would lift a key still held. The caller
    /// is the side that owns the terminal and asked, so it is the caller that says.
    pub key_releases_reported: bool,
    /// Whether the compositor asks each toplevel to run fullscreen.
    ///
    /// `gui --no-fullscreen` sets this false. The output still fills the pane and resize configures
    /// still carry its size; only the fullscreen state is left out of the client's configure.
    pub fullscreen: bool,
}

/// How long one [`WaylandServer::step`] turn dispatches for at most.
pub const STEP_TIMEOUT: Duration = Duration::from_millis(4);

/// The physical mode an output of `logical` size advertises at `dpi`.
///
/// An output is a mode in pixels plus a scale, and the logical size a client is told is the
/// mode divided by that scale. The session holds the logical number because that is the one a
/// configure carries; this is the one multiplication back to the pane's own pixels.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub(crate) fn mode_size(logical: (u32, u32), dpi: f64) -> (u32, u32) {
    let side = |units: u32| ((f64::from(units) * dpi).round() as u32).max(1);
    (side(logical.0), side(logical.1))
}

/// A monotonic timestamp for event delivery, since process start.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub(crate) fn server_time() -> u32 {
    static BOOT: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    BOOT.get_or_init(Instant::now).elapsed().as_millis() as u32
}

/// The headless Wayland session, owned by the caller and driven inline.
pub struct WaylandServer {
    /// The session state: the root client, its windows, the seat, the X11 side.
    state: State,
    event_loop: EventLoop<'static, State>,
    display: Display<State>,
    socket: ListeningSocket,
    /// Absolute path of the listening socket, for `WAYLAND_DISPLAY`.
    socket_name: PathBuf,
    /// Private per-session dir holding our socket, made inside the caller's
    /// `XDG_RUNTIME_DIR` so a client that resolves its display name finds it there.
    /// Removed on drop.
    runtime_dir: PathBuf,
    /// The wl_output global, kept alive for the session's lifetime.
    _output_global: GlobalId,
    /// Where the window the program drew is announced, once there is one.
    ///
    /// A channel rather than a lookup, because a program has to connect and commit before it has a
    /// window at all: a turn of the session is what notices the commit, and this is where the news
    /// leaves. One-shot because a session has one root, and taken once because a sender is spent by
    /// the send that answers it.
    ///
    /// `Weak`, because the window is the session's: it lives exactly as long as this side owns it,
    /// and a handle that kept it alive would be the receiver deciding when the session's window
    /// dies.
    root_sender: Option<tokio::sync::oneshot::Sender<Weak<Window>>>,
    /// The other end of it, until somebody asks for the window.
    ///
    /// Taken rather than lent, because awaiting a receiver consumes it: a session has one root, and
    /// asking twice asks about a window that was already handed over.
    root: Option<tokio::sync::oneshot::Receiver<Weak<Window>>>,
}

impl WaylandServer {
    /// Start the headless session: display, private socket, the single output,
    /// the seat, and the XWayland server.
    #[cfg_attr(feature = "tracy", tracing::instrument(name = "wayland.new", skip_all))]
    pub fn new(options: Options) -> Result<Self, CompError> {
        // A private runtime dir, isolated from the caller's (Hyprland's): the
        // child's `XDG_RUNTIME_DIR` points here, so the only Wayland socket it
        // can auto-discover is ours.
        let runtime_dir = Self::new_runtime_dir()?;

        let display = Display::new().map_err(|e| CompError::Server(e.to_string()))?;
        let dh = display.handle();

        // The channel the window the program draws is announced on: the wait is the caller's, and
        // the news is this session's, because only a turn notices a client has committed.
        let (root_sender, root) = tokio::sync::oneshot::channel();

        // The socket is bound inside the runtime dir, at a free name.
        let (socket, socket_name) = Self::new_socket(&runtime_dir)?;

        // The one output, at the resolution the session is asked for; the
        // window fills it.
        let output = Self::new_output(options.resolution, options.dpi, options.refresh_hz)?;
        let output_global = output.create_global::<State>(&dh);

        // The globals, the seat with its keyboard and pointer, and the output.
        let state = State::new(&dh, output, options)?;

        let event_loop: EventLoop<'static, State> =
            EventLoop::try_new().map_err(|e| CompError::Server(e.to_string()))?;
        Self::start_xwayland(&dh, &event_loop)?;

        Ok(WaylandServer {
            state,
            event_loop,
            display,
            socket,
            socket_name,
            runtime_dir,
            _output_global: output_global,
            root_sender: Some(root_sender),
            root: Some(root),
        })
    }

    fn start_xwayland(
        dh: &DisplayHandle,
        event_loop: &EventLoop<'static, State>,
    ) -> Result<(), CompError> {
        let (xwayland, xwayland_client) = XWayland::spawn(
            dh,
            None,
            std::iter::empty::<(String, String)>(),
            true,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        )
        .map_err(|e| CompError::Spawn(format!("XWayland: {e}")))?;
        let loop_handle = event_loop.handle();
        let xwayland_loop = loop_handle.clone();
        loop_handle
            .insert_source(xwayland, move |event, _, state| match event {
                XWaylandEvent::Ready {
                    x11_socket,
                    display_number,
                } => match X11Wm::start_wm(
                    xwayland_loop.clone(),
                    x11_socket,
                    xwayland_client.clone(),
                ) {
                    Ok(wm) => {
                        state.globals.x11_wm = Some(wm);
                        state.x11_display = Some(Ok(format!(":{display_number}")));
                    }
                    Err(error) => {
                        state.x11_display = Some(Err(error.to_string()));
                    }
                },
                XWaylandEvent::Error => {
                    state.x11_display = Some(Err("XWayland exited during startup".into()));
                }
            })
            .map_err(|e| CompError::Server(e.to_string()))?;
        Ok(())
    }

    /// The wait for the window the program drew, taken once.
    ///
    /// The wait is the caller's to hold and this session's to answer: a turn is what notices a
    /// client has committed, and [`WaylandServer::step`] is that turn. Taken rather than lent
    /// because awaiting a receiver consumes it, and a session has one root.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn take_root_receiver(&mut self) -> Option<tokio::sync::oneshot::Receiver<Weak<Window>>> {
        self.root.take()
    }

    /// A private runtime dir holding the session's socket, inside the caller's
    /// `XDG_RUNTIME_DIR`.
    ///
    /// Inside `XDG_RUNTIME_DIR` and not under `/tmp`, because that is the one place a
    /// Wayland client looks: every toolkit resolves a display name against it, whatever
    /// `WAYLAND_DISPLAY` says. A socket in `/tmp` is reachable by its absolute path and by
    /// nothing else, which is why a program that looks the name up for itself reports "we
    /// don't have any display" while holding the path.
    ///
    /// `TMPDIR` is not used for this: it is whatever launched us, and under a shell it is
    /// a per-shell directory a grandchild does not inherit.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new_runtime_dir() -> Result<PathBuf, CompError> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let runtime_dir = base.join(format!(
            "tuigui-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&runtime_dir)
            .map_err(|e| CompError::Server(format!("create runtime dir: {e}")))?;
        Ok(runtime_dir)
    }

    /// Bind the session's private socket, picking a free name under the
    /// runtime dir. Returns the socket and the path it was bound at.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new_socket(runtime_dir: &Path) -> Result<(ListeningSocket, PathBuf), CompError> {
        let mut name = format!("wayland-{}", std::process::id());
        let mut socket_path = runtime_dir.join(&name);
        let mut attempts = 0u32;
        let socket = loop {
            match ListeningSocket::bind_absolute(socket_path.clone()) {
                Ok(s) => break s,
                Err(smithay::reexports::wayland_server::BindError::AlreadyInUse) => {
                    attempts += 1;
                    if attempts > 64 {
                        return Err(CompError::Server(format!(
                            "no free socket name under {}",
                            runtime_dir.display()
                        )));
                    }
                    // Some collision in our private dir; try the next suffix.
                    name = format!("wayland-{}-{attempts}", std::process::id());
                    socket_path = runtime_dir.join(&name);
                }
                Err(e) => {
                    return Err(CompError::Server(format!("bind socket: {e}")));
                }
            }
        };
        // `bind_absolute` does not populate the auto-name (that's a `bind`/
        // `bind_auto` convenience); the absolute path we bound is the socket.
        Ok((socket, socket_path))
    }

    /// The session's single output: the one window fills it.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new_output(
        resolution: (u32, u32),
        dpi: f64,
        hz: u32,
    ) -> Result<smithay::output::Output, CompError> {
        use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};

        let (w, h) = mode_size(resolution, dpi);
        let (w, h) = (w as i32, h as i32);
        let mode = Mode {
            size: (w, h).into(),
            refresh: (hz * 1000) as i32,
        };
        let output = Output::new(
            "wayland-headless".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                model: "wayland".into(),
                make: "wayland".into(),
            },
        );
        // The third argument is the output's `Scale`, which is what a client
        // reads to decide how many buffer pixels one logical pixel is worth.
        // It is advertised here and the mode is left alone, so a client that
        // honours it draws the same interface larger rather than the window
        // changing size.
        //
        // `wl_output` can only carry an integer, and only the ceiling would keep
        // an integer client at the pane's size -- but 1.25 ceilinged is 2, and a
        // client that draws twice its logical size commits a buffer 1.6 times the
        // pane, which nothing here can shrink. The integer is therefore the floor:
        // an integer client draws at 1x and its buffer is *smaller* than the pane,
        // never larger. The exact fraction travels on `wp_fractional_scale_v1`,
        // advertised in `State::new` and answered with `Options::dpi` in
        // `handlers/fractional_scale.rs`, so a client that supports it draws at
        // 1.25 and its buffer is the pane's size.
        //
        // A buffer smaller than the pane is drawn at its own size, leaving the
        // rest of the pane empty. Stretching it to fill would be the other
        // answer, and it is not this one: the picture would be resampled by
        // whoever draws it, and a client that rounded the scale down is exactly
        // the case where that shows.
        let advertised = Scale::Integer(dpi.floor().max(1.0) as i32);
        output.change_current_state(Some(mode), None, Some(advertised), Some((0, 0).into()));
        output.set_preferred(mode);
        Ok(output)
    }

    /// The output's resolution in **logical** pixels: the number every configure carries.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn size(&self) -> (u32, u32) {
        self.state.server_size
    }

    /// The root window's tree, shared by the `Arc` the tree keeps it under:
    /// the strong share from which weak handles are minted.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn root_tree(&self) -> Option<Arc<Window>> {
        self.state
            .root_client
            .as_ref()?
            .root_window
            .read()
            .unwrap()
            .clone()
    }

    /// Whether the session's program is still running.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn is_running(&self) -> bool {
        self.state
            .root_client
            .as_ref()
            .is_some_and(|root| root.is_running())
    }

    /// The command a client is launched with: a native Wayland client
    /// connects to us via `WAYLAND_DISPLAY`; an X11-only one falls back to
    /// our XWayland via `DISPLAY` (routed separately, in `route_display`).
    ///
    /// `WAYLAND_DISPLAY` is the socket's **absolute path**, not a name. A bare name is
    /// resolved against `XDG_RUNTIME_DIR`, and the only way to make that point at us
    /// would be to override `XDG_RUNTIME_DIR` — which is the session directory, shared
    /// with dbus, audio, and everything else under `$XDG_RUNTIME_DIR`. Overriding it
    /// breaks all of that, and it does not survive a process in between: a program that
    /// spawns its own child hands it a runtime dir and a socket name that no longer
    /// agree, and the child finds no display at all. An absolute path needs neither,
    /// and travels through any number of grandchildren unchanged.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new_command(
        mut command: std::process::Command,
        socket_name: &Path,
    ) -> std::process::Command {
        command
            .env("WAYLAND_DISPLAY", socket_name)
            .env("XDG_SESSION_TYPE", "wayland");
        // Every switch a toolkit reads to *choose* a backend, removed rather than overridden:
        // what is left is `WAYLAND_DISPLAY` naming this session, and a client that reads that
        // has no reason to look elsewhere. A value inherited from whoever launched this process
        // is a guess about a display stack that is not the one the program is being put in:
        // under a multiplexer these are set for *its* compositor, and a client that honours them
        // tries a socket that is not this session's and reports "no display" while the socket it
        // was named sits right there.
        for name in [
            "WAYLAND_SOCKET",
            "GDK_BACKEND",
            "QT_QPA_PLATFORM",
            "QT_QPA_PLATFORMTHEME",
            "SDL_VIDEODRIVER",
            "OZONE_PLATFORM",
            "ELECTRON_OZONE_PLATFORM_HINT",
            "CLUTTER_BACKEND",
            "HYPRLAND_INSTANCE_SIGNATURE",
            "SWAYSOCK",
        ] {
            command.env_remove(name);
        }
        // Every switch a toolkit reads to draw its own chrome off: the session answers
        // `server_side` over xdg-decoration, and a client that cannot be told draws
        // nothing either, which is the outcome this session wants. GTK reads GTK_CSD even
        // where it ignores the decoration configure; Qt drops its decoration object
        // entirely on the second; SDL/libdecor loses the library it would fall back to
        // client-side drawing with, and negotiates xdg-decoration natively instead.
        // Chromium, Electron and Firefox read none of these; they follow the protocol.
        command
            .env("GTK_CSD", "0")
            .env("QT_WAYLAND_DISABLE_WINDOWDECORATION", "1")
            .env("SDL_VIDEO_WAYLAND_ALLOW_LIBDECOR", "0");
        command
    }

    /// Point `DISPLAY` at our XWayland, but not before its window manager
    /// holds `WM_S0`: an X11 client that connects earlier dies with "Can't
    /// open display". Stepping drives the XWayland source until the display
    /// is advertised or XWayland reports an error.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn route_display(&mut self, command: &mut std::process::Command) -> Result<(), CompError> {
        loop {
            match &self.state.x11_display {
                Some(Ok(d)) => {
                    command.env("DISPLAY", d.clone());
                    return Ok(());
                }
                Some(Err(error)) => {
                    return Err(CompError::Server(error.clone()));
                }
                None => {
                    self.step(Duration::from_millis(10));
                }
            }
        }
    }

    /// Spawn `command` into the session and return at once.
    ///
    /// Native Wayland clients reach our private socket via `WAYLAND_DISPLAY`;
    /// X11-only clients are routed to the XWayland server we own via `DISPLAY`.
    ///
    /// Nothing is waited for. The child has not connected yet, so it has no
    /// window: the caller learns about both by advancing the server and asking
    /// `root_tree` again, which is what makes the loop the caller's to own.
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "wayland.spawn", skip_all)
    )]
    pub fn spawn(
        &mut self,
        command: std::process::Command,
    ) -> std::io::Result<std::io::PipeReader> {
        let program = command.get_program().to_string_lossy().into_owned();
        tracing::info!(program = %program, "spawning client");

        // The command that can reach both display stacks, scrubbed of
        // everything that could reach a host compositor.
        let mut command = Self::new_command(command, &self.socket_name);

        // Both display stacks are always available; step until XWayland is up.
        self.route_display(&mut command)
            .map_err(|e| std::io::Error::other(e.to_string()))?;

        // What the child is told, said out loud: a program that reports "no display"
        // cannot be asked which value it read, so the value goes in the log next to
        // whether the socket is really there. The diff between this line and what the
        // program says is the whole diagnosis.
        //
        // Through `log`, not `tracing`: the binary installs a `log` capturer, and a
        // `tracing` event only reaches it when no tracing subscriber is installed. The
        // profiler build installs one that keeps every event to itself.
        log::info!(
            "launching {} with WAYLAND_DISPLAY={} (socket exists: {})",
            program,
            self.socket_name.display(),
            self.socket_name.exists()
        );
        // The program's words come back to the caller rather than going to a file: the
        // caller is the side that shows them, and it drains them for as long as the
        // program runs. Draining is what makes a pipe safe here — one nobody reads fills,
        // and a program blocked writing to a full one never draws.
        //
        // One pipe for both streams, made here rather than by `Stdio::piped()` so that the
        // child can be given the *same* write end twice: `piped()` makes a pipe per stream,
        // and two pipes are two orderings with no way to interleave them back. Through one,
        // a printed line and a reported failure arrive in the order they were written.
        let (reader, writer) = std::io::pipe()?;
        command.stdout(writer.try_clone()?);
        command.stderr(writer);
        let child = command
            .spawn()
            .map_err(|e| std::io::Error::other(format!("{program}: {e}")))?;

        // The child becomes the session's root client; its connection
        // attaches at the next step.
        self.state
            .attach_root_client(child)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(reader)
    }

    /// Advance the session: accept new clients, drain their input mailboxes,
    /// dispatch their protocol, fire pending frame callbacks, and flush
    /// everything back down the sockets.
    ///
    /// The server only moves forward when this is called, so the caller's loop
    /// is the session's heartbeat.
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "wayland.step", level = "trace", skip(self))
    )]
    pub fn step(&mut self, _timeout: Duration) {
        let WaylandServer {
            state,
            event_loop,
            display,
            socket,
            ..
        } = self;

        // New clients on our private socket. The socket is polled here rather
        // than as a loop source, so `step` owns every part of the turn.
        {
            let _accept = tracing::trace_span!("wayland.step.accept").entered();
            while let Ok(Some(stream)) = socket.accept() {
                if let Err(e) = state.accept_client(stream) {
                    log::warn!("a connection was not admitted: {e}");
                }
            }
        }

        // Queued inputs dispatch here, against the window each queue came
        // from, so they land at a well-defined point in the protocol stream.
        {
            let _inputs = tracing::trace_span!("wayland.step.inputs").entered();
            state.dispatch_inputs();
        }

        {
            let _dispatch = tracing::trace_span!("wayland.step.event_loop").entered();
            // A ceiling on how fast the caller's loop can turn. Not zero: a free-running loop
            // wakes for every mouse motion the terminal reports — any-event tracking sends one
            // per pixel — and pays a full step for each, so the pane stops redrawing while the
            // pointer moves rather than because of it.
            //
            // Not `None` either, which calloop reads as "wait without a duration limit": that
            // parks this call until a client speaks, and since this loop is what steps the
            // session, nothing draws at all.
            if let Err(e) = event_loop.dispatch(Some(Duration::from_millis(2)), state) {
                log::warn!("the event loop did not dispatch: {e}");
            }
        }
        {
            let _clients = tracing::trace_span!("wayland.step.clients").entered();
            if let Err(e) = display.dispatch_clients(state) {
                log::warn!("the display did not dispatch: {e}");
            }
        }
        {
            let _flush = tracing::trace_span!("wayland.step.flush").entered();
            if let Err(e) = display.flush_clients() {
                log::warn!("the display did not flush: {e}");
            }
        }

        // The window the program drew, announced the first turn there is one. Taken rather than
        // kept, because a sender is spent by the send that answers the wait.
        if let Some(root) = self.root_tree() {
            if let Some(sender) = self.root_sender.take() {
                // A send that fails is the caller having given up on this session: nothing to
                // report to it, and nothing left for the window to be handed to.
                let _ = sender.send(Arc::downgrade(&root));
            }
        }
    }

    /// Resize the session: the output's mode, and the resolution future
    /// windows are configured and captured at. Windows are not re-configured
    /// here; whoever wants one resized asks the window itself, through
    /// `wayland::Window::set_size`.
    ///
    /// `size` is logical, like [`Options::resolution`]; the mode the output advertises is that
    /// multiplied back by the session's scale, so the pane keeps its pixels.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn set_size(&mut self, size: (u32, u32)) {
        let (w, h) = mode_size(size, self.state.options.dpi);
        let mode = smithay::output::Mode {
            size: (w as i32, h as i32).into(),
            refresh: (self.state.options.refresh_hz * 1000) as i32,
        };
        self.state
            .output
            .change_current_state(Some(mode), None, None, None);
        self.state.output.set_preferred(mode);
        self.state.server_size = size;
        log::info!("resized the session to {}x{}", size.0, size.1);
    }
}

impl Drop for WaylandServer {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.runtime_dir);
    }
}
