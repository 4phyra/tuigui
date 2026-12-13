//! The server state: the session's fields, connection admission, XWayland
//! startup, and the frame-callback replay.

use std::process::Child;
use std::sync::Arc;

use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::input::keyboard::XkbConfig;
use smithay::input::{Seat, SeatState};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::Serial;
use smithay::wayland::compositor::CompositorState;
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufState};
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::xwm::X11Wm;

use crate::client::RootClient;
use crate::CompError;

/// The Smithay-registered protocol state: what every handler impl returns.
/// Registration, not policy.
pub struct Globals {
    pub compositor_state: CompositorState,
    pub xdg_shell_state: smithay::wayland::shell::xdg::XdgShellState,
    /// XDG window decorations: the global a toolkit asks "who draws my titlebar" on.
    ///
    /// Held for its global, never read — constructing it publishes
    /// `zxdg_decoration_manager_v1` and dropping it withdraws that global. Without it,
    /// GTK and Qt assume client-side decorations are wanted and draw their own frame
    /// around every window, which is chrome this session never asked for and cannot
    /// place.
    #[allow(dead_code)]
    pub xdg_decoration_state: smithay::wayland::shell::xdg::decoration::XdgDecorationState,
    pub shm_state: ShmState,
    /// The `linux-dmabuf` import state: what clients may commit as a GPU
    /// buffer instead of copying pixels through `wl_shm`.
    pub dmabuf_state: DmabufState,
    /// The global the import state published. `None` on a machine with no
    /// render node: clients then keep the shm path rather than being told a
    /// dmabuf will work.
    #[allow(dead_code)]
    pub dmabuf_global: Option<DmabufGlobal>,
    /// Clipboard / drag-and-drop. Required by GTK: it refuses to open a
    /// Wayland display entirely if `wl_data_device_manager` is absent.
    pub data_device_state: DataDeviceState,
    /// X11 surface association (the `xwayland_shell` global).
    pub xwayland_shell_state: XWaylandShellState,
    pub seat_state: SeatState<crate::State>,
    /// Held for its global, never read: constructing it publishes the
    /// `zxdg_output_manager_v1` global, and dropping it withdraws that global.
    #[allow(dead_code)]
    pub output_state: OutputManagerState,
    /// The `wp_fractional_scale_v1` global: the one channel that carries a scale like 1.25
    /// without rounding it up to 2, which is what a client would otherwise draw at.
    #[allow(dead_code)]
    pub fractional_scale_state: FractionalScaleManagerState,
    /// The `wp_viewporter` global: the destination a client sets on a fractionally scaled
    /// buffer, which is how the buffer it commits is mapped back onto the logical size it
    /// was configured with. Toolkits that only take the fractional path when both globals
    /// are present (GTK) need this one too.
    #[allow(dead_code)]
    pub viewporter_state: smithay::wayland::viewporter::ViewporterState,
    /// The running X11 window manager, once XWayland is ready.
    pub x11_wm: Option<X11Wm>,
}

/// The session: the root client's window tree, the helpers, the scales, the
/// X11 side.
#[derive(derive_getters::Getters)]
pub struct State {
    /// The Smithay-registered protocol objects (see [`Globals`]).
    pub globals: Globals,
    /// The single present output. Used to send `wl_surface.enter` so committed
    /// surfaces know an output is attached (Firefox waits for this before the
    /// WebRender presents content).
    pub output: smithay::output::Output,
    pub seat: Seat<Self>,
    pub display_handle: DisplayHandle,
    /// Everything the caller said when it started the session: the output's size and scale, the
    /// size an uncommitted window is proposed, and what the terminal can report.
    ///
    /// Kept whole rather than copied field by field: the caller's answer about the terminal is a
    /// fact about this session, and a field per answer would be one more thing to keep in step
    /// with the struct it came from.
    pub options: crate::Options,
    /// The pane's size in pixels: the caller's to change, on a resize.
    pub server_size: (u32, u32),
    /// The last serial this session handed out; bumped by [`State::next_serial`].
    serial: u64,
    /// The root client, once the caller spawned it: its process, its root
    /// window tree, and the helpers it started.
    ///
    /// A strong `Arc`, not a `Weak`, and that is not an oversight. Smithay's connection
    /// slot does own the record — but only from the moment `insert_client` runs, and the
    /// record is made before the program has even connected. A `Weak` here would be dead
    /// in the gap between the spawn and the connection, so the session would lose its
    /// root client before the program that owns it had a chance to say anything.
    ///
    /// Holding it strongly costs nothing: the slot and this field share one count, and
    /// when the connection ends the slot drops its share, leaving this one.
    pub root_client: Option<Arc<RootClient>>,
    /// X11 display number for the XWayland server, once its WM is up —
    /// `Some(Ok(":n"))` when advertised, `Some(Err(why))` when XWayland is
    /// known to be unavailable. Read at `spawn` time to set `DISPLAY` for
    /// X11-routed clients.
    pub x11_display: Option<std::result::Result<String, String>>,
    /// Commits that arrived before the surface had a window to draw into.
    ///
    /// A client may commit between being configured and being admitted: `xdg-shell`
    /// sends the configure while the window is still being built, and Wayland delivers
    /// that first commit before the window exists. The commit used to be dropped, and
    /// the window it belonged to then never had pixels — nothing else asks it to draw,
    /// because frame callbacks are fired by `capture`, which only runs once a window
    /// exists.
    ///
    /// Held by surface, drained by the admission that creates the window. Bounded by the
    /// number of surfaces mid-admission, which is one per client at a time.
    pub pending_commits: std::collections::HashMap<
        smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        crate::window::Committed,
    >,
}

impl State {
    /// Build the session state: the globals, the seat with its keyboard and
    /// pointer, and the single output.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn new(
        dh: &DisplayHandle,
        output: smithay::output::Output,
        options: crate::Options,
    ) -> Result<Self, CompError> {
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(dh, "compositor");
        let mut dmabuf_state = DmabufState::new();
        // The advertised set is exactly what the encoder imports: linear RGBA (imported as a
        // VAAPI surface, converted by the GPU) and NV12 (mapped straight in).
        let dmabuf_global = Some(
            dmabuf_state.create_global_with_default_feedback::<Self>(
                dh,
                &DmabufFeedbackBuilder::new(render_node()?, dmabuf_formats())
                    .build()
                    .map_err(|e| CompError::Server(format!("linux-dmabuf feedback: {e}")))?,
            ),
        );
        let state = State {
            globals: Globals {
                compositor_state: CompositorState::new::<Self>(dh),
                xdg_shell_state: smithay::wayland::shell::xdg::XdgShellState::new::<Self>(dh),
                // Advertised so a toolkit can ask who decorates its windows, and answered
                // `server_side` in `handlers/decoration.rs`. The protocol is advisory — a
                // client may draw its own chrome regardless — but a client that never sees
                // this global has no way to hear the answer at all.
                xdg_decoration_state:
                    smithay::wayland::shell::xdg::decoration::XdgDecorationState::new::<Self>(dh),
                shm_state: ShmState::new::<Self>(
                    dh,
                    vec![
                        smithay::reexports::wayland_server::protocol::wl_shm::Format::Argb8888,
                        smithay::reexports::wayland_server::protocol::wl_shm::Format::Xrgb8888,
                    ],
                ),
                data_device_state: DataDeviceState::new::<Self>(dh),
                dmabuf_state,
                dmabuf_global,
                // The xwayland_shell global is what lets X11 apps (routed
                // through XWayland) hand us their surfaces. Its global is
                // created here; the XWayland server and the X11 WM are spawned
                // by the caller.
                xwayland_shell_state: XWaylandShellState::new::<Self>(dh),
                seat_state,
                output_state: OutputManagerState::new_with_xdg_output::<Self>(dh),
                fractional_scale_state: FractionalScaleManagerState::new::<Self>(dh),
                viewporter_state: smithay::wayland::viewporter::ViewporterState::new::<Self>(dh),
                x11_wm: None,
            },
            output,
            seat: seat.clone(),
            display_handle: dh.clone(),
            options,
            server_size: options.resolution,
            serial: 0,
            root_client: None,
            x11_display: None,
            pending_commits: std::collections::HashMap::new(),
        };
        seat.add_keyboard(XkbConfig::default(), 200, 25)
            .map_err(|e| CompError::Server(format!("keyboard init: {e}")))?;
        seat.add_pointer();
        Ok(state)
    }

    /// Record the spawned child: this becomes the session's root client.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn attach_root_client(&mut self, child: Child) -> Result<(), CompError> {
        if self.root_client.is_some() {
            return Err(CompError::Spawn(
                "the session already has a root client".into(),
            ));
        }
        self.root_client = Some(Arc::new(RootClient::new(child)));
        Ok(())
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn next_serial(&mut self) -> Serial {
        self.serial = self.serial.wrapping_add(1);
        Serial::from(self.serial as u32)
    }
}

/// The first DRM render node's `dev_t`: the device a client's dmabuf is
/// imported against.
///
/// `None` when this machine exposes no render node, which is a machine with no
/// GPU import path — the global is left unpublished rather than advertised and
/// then failing every import.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn dmabuf_formats() -> [Format; 3] {
    [Fourcc::Argb8888, Fourcc::Xrgb8888, Fourcc::Nv12].map(|code| Format {
        code,
        modifier: Modifier::Linear,
    })
}

fn render_node() -> Result<libc::dev_t, CompError> {
    // The node's own device number is what the protocol's `main_device` names, and smithay
    // already knows how to read it off a path — `DrmNode` is also what checks that the path
    // is a DRM render node rather than a plain file.
    let mut nodes: Vec<std::path::PathBuf> = std::fs::read_dir("/dev/dri")
        .map_err(|e| CompError::Server(format!("reading /dev/dri: {e}")))?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("renderD").then(|| entry.path())
        })
        .collect();
    nodes.sort();
    let path = nodes.into_iter().next().ok_or_else(|| {
        CompError::Server("no /dev/dri/renderD* node to import a dmabuf with".into())
    })?;
    let node = smithay::backend::drm::DrmNode::from_path(&path)
        .map_err(|e| CompError::Server(format!("{}: {e}", path.display())))?;
    Ok(node.dev_id())
}
