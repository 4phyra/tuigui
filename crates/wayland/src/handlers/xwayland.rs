//! XWayland glue: the X11 window manager handler and X11 window admission.
//!
//! XWayland lets X11-only apps (glxgears, old GTK/Qt, xterm, ...) render
//! through our headless session. It exposes, to those clients, an X11 server
//! whose drawing is redirected onto `wl_surface`s that reach us like any
//! other Wayland surface. Smithay turns almost the entire classic reparenting
//! XWM job over to us: we must grant window mapping, keep the window
//! configured to fill our single output, and admit a mapped window into the
//! root client's window tree like an xdg toplevel would be.

use std::os::unix::io::OwnedFd;
use std::sync::Arc;

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::{Reorder, ResizeEdge, X11Surface, X11Wm, XwmHandler, XwmId};

use crate::state::State;
use crate::window::{UnifiedSurface, Window};

impl XwmHandler for State {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.globals
            .x11_wm
            .as_mut()
            .expect("XWM handler invoked before the X11 WM was started")
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        tracing::debug!(window = window.window_id(), "x11: new window");
        if window.is_override_redirect() {
            return;
        }
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {
        tracing::debug!("x11: new override-redirect window (ignored)");
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        tracing::debug!(window = window.window_id(), "x11: map request");
        // Grant the mapping first (the client draws at the size it requested),
        // then admit. We do NOT force a full-screen configure at map time:
        // X11 clients like glxgears draw at the size they asked for and can
        // withdraw+recreate the window if a WM slams a different size on them
        // before they've presented. The output-size override happens only on
        // an explicit `configure_request`.
        let _ = window.set_mapped(true);
        self.admit_x11(&window);
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn unmapped_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        // Only drop the window we admitted. XWayland regularly creates and
        // destroys helper windows (tooltips, override-redirect, transient
        // bookkeeping) that share the same client; clearing the tree for those
        // would wipe the live capture surface mid-session.
        let Some(surface) = window.wl_surface() else {
            return;
        };
        let Some(root) = self.root_client.as_ref() else {
            return;
        };
        let was_root = {
            let tree = root.root_window.read().unwrap();
            tree.as_ref()
                .is_some_and(|tree| tree.surface.is_surface(&surface))
        };
        if was_root {
            *root.root_window.write().unwrap() = None;
            self.root_client = None;
            tracing::debug!("x11: admitted window destroyed; dropping the root slot");
        } else if let Some(tree) = root.root_window.read().unwrap().as_ref() {
            tree.remove_surface(&surface);
        }
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _x: Option<i32>,
        _y: Option<i32>,
        _w: Option<u32>,
        _h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        // The client asks to resize/move itself; we keep it full-output.
        let (w, h) = crate::mode_size(self.server_size, self.options.dpi);
        let full = Rectangle::<i32, Logical>::from_size((w as i32, h as i32).into());
        let _ = window.configure(full);
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn resize_request(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _button: u32,
        _resize_edge: ResizeEdge,
    ) {
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn move_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32) {}

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn send_selection(
        &mut self,
        _xwm: XwmId,
        _selection: SelectionTarget,
        _mime_type: String,
        _fd: OwnedFd,
    ) {
        // We never allow_selection_access, so this must not be called.
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        false
    }
}

impl XWaylandShellHandler for State {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.globals.xwayland_shell_state
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn surface_associated(&mut self, _xwm: XwmId, _wl_surface: WlSurface, window: X11Surface) {
        // Association gives us the wl_surface for an X11 window. If we haven't
        // admitted it at map time (ordering can vary), do it now.
        self.admit_x11(&window);
    }
}

impl State {
    /// Admit an X11 client's surface into the root client's window tree.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn admit_x11(&mut self, window: &X11Surface) {
        let Some(surface) = window.wl_surface() else {
            return;
        };
        let Some(root) = self.root_client.clone() else {
            return;
        };
        let mut tree = root.root_window.write().unwrap();
        if tree
            .as_ref()
            .is_some_and(|tree| tree.surface.is_surface(&surface))
        {
            return;
        }
        let size = if tree.is_some() {
            self.options.default_window_size
        } else {
            self.server_size
        };
        let win = Arc::new(Window::new(
            UnifiedSurface::X11(window.clone()),
            size,
            self.options.dpi,
            self.options.fullscreen,
        ));
        let target = match tree.as_ref() {
            Some(parent) => {
                parent.children.write().unwrap().push(win.clone());
                let _ = parent.new_children.send(Arc::downgrade(&win));
                parent.clone()
            }
            None => {
                *tree = Some(win.clone());
                win
            }
        };
        drop(tree);
        if let Some(committed) = self.pending_commits.remove(&surface) {
            target.adopt(committed);
        }
        self.output.enter(&surface);
        log::info!("admitted an X11 window into the root client's tree");
    }
}
