//! `wl_compositor` handler: buffer commits become owned pixels.

use smithay::backend::allocator::Buffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Size};
use smithay::wayland::compositor::{
    BufferAssignment, CompositorHandler, CompositorState, SurfaceAttributes,
};
use smithay::wayland::viewporter::ViewportCachedState;

use crate::state::State;
use crate::utils::{dmabuf_of, map_rgba};
use crate::window::{Committed, Pixels};

/// The size a committed picture is placed at: the logical extent its viewport destination names,
/// in the pane's own pixels.
///
/// A client that draws at a fractional scale renders into a buffer of its own choosing -- larger
/// than the destination, because that is what the destination is for -- and names the logical
/// extent separately. The buffer's own width is an allocation, and taking it for the window's
/// size is a picture that changes width whenever the allocator pads differently.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn placed_size(
    buffer: (i32, i32),
    destination: Option<Size<i32, Logical>>,
    dpi: f64,
) -> (u32, u32) {
    match destination {
        Some(d) => {
            let side = |units: i32| ((f64::from(units) * dpi).round() as u32).max(1);
            (side(d.w), side(d.h))
        }
        None => (buffer.0.max(1) as u32, buffer.1.max(1) as u32),
    }
}

impl CompositorHandler for State {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.globals.compositor_state
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn client_compositor_state<'a>(
        &self,
        client: &'a smithay::reexports::wayland_server::Client,
    ) -> &'a smithay::wayland::compositor::CompositorClientState {
        crate::client::compositor_client_state(client)
            .expect("client has neither RootClient, SubClient nor XWaylandClientData")
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(name = "wayland.commit", skip_all, fields(surface = ?surface.id())))]
    fn commit(&mut self, surface: &WlSurface) {
        // Software compositing: read the committed buffer straight into the
        // owning client's window and accumulate damage. (No renderer-side
        // on_commit_buffer_handler — we don't run a GPU renderer.)

        // Whose connection produced this commit: the root's, a sub's, or
        // XWayland's.
        let client = match surface.client() {
            Some(client) => client,
            None => return,
        };
        if let Some(root) = client.get_data::<crate::client::RootClient>() {
            let tree = root.root_window.read().unwrap().clone();
            match tree.and_then(|tree| crate::window::Window::commit_target(&tree, surface)) {
                Some(win) => commit_into(&win, surface, self.options.dpi),
                None => hold(self, surface),
            }
        } else if let Some(sub) = client.get_data::<crate::client::SubClient>() {
            // A program's own second connection draws into the root's tree (see
            // `xdg_shell::new_toplevel`), so its commits are looked up there and not in the
            // sub-client's empty tree — which would hold every picture forever.
            //
            // TODO: this rule is the same one `xdg_shell::new_toplevel` applies; both should be
            // reviewed by a human and refactored into one place that answers "which tree does
            // this connection's surface belong to".
            let own_connection = self
                .root_client
                .as_ref()
                .is_some_and(|root| root.child.id() == sub.pid);
            let tree = match own_connection {
                true => self
                    .root_client
                    .as_ref()
                    .and_then(|root| root.root_window.read().unwrap().clone()),
                false => sub.root_window.read().unwrap().clone(),
            };
            match tree.and_then(|tree| crate::window::Window::commit_target(&tree, surface)) {
                Some(win) => commit_into(&win, surface, self.options.dpi),
                // A client may commit between being configured and being admitted:
                // `xdg-shell` sends the configure while the window is still being built,
                // and this commit arrives before the window exists. Holding it is what
                // gives the window its first picture — nothing else would ask the client
                // to draw again, because frame callbacks are fired by `capture`, which
                // only runs once a window exists.
                None => hold(self, surface),
            }
        } else {
            // XWayland's connection: its admitted surface is the root
            // client's window.
            let admitted = self
                .root_client
                .as_ref()
                .and_then(|root| root.root_window.read().unwrap().clone())
                .map(|tree| tree.surface.wl_surface().clone());
            if let Some(admitted) = admitted {
                let is_win = admitted == *surface;
                let is_kid = !is_win
                    && smithay::wayland::compositor::get_parent(surface)
                        .map(|p| p == admitted)
                        .unwrap_or(false);
                if !(is_win || is_kid) {
                    return;
                }
                if let Some(win) = self
                    .root_client
                    .as_ref()
                    .and_then(|root| root.root_window.read().unwrap().clone())
                {
                    commit_into(&win, surface, self.options.dpi);
                }
            }
        }
    }
}

/// Hold a commit whose surface has no window yet.
///
/// A dmabuf is held as it is: it is the client's memory, so there is nothing to copy and
/// nothing to release until the window takes the picture. An shm buffer is copied out now,
/// because the buffer is released immediately after the commit: waiting until the window
/// exists would mean reading a buffer the client has already been told to reuse.
///
/// Every such buffer is still released if it cannot be held — a client waiting on
/// `wl_buffer.release` would otherwise never draw again, and the window would be waiting for
/// a picture from a client that is waiting for its buffer.
#[cfg_attr(feature = "tracy", tracing::instrument(name = "wayland.hold", skip_all, fields(surface = ?surface.id())))]
fn hold(state: &mut State, surface: &WlSurface) {
    // A surface with a parent is a subsurface: client-side decorations, a tooltip, a cursor. It
    // belongs to the window that owns it rather than being a window of its own, so it will never
    // be admitted — holding its picture would be a leak that grows once per commit.
    //
    // Its buffer is still released: a buffer held is a client that never draws again, and for a
    // subsurface that is every decoration the program paints.
    let parented = smithay::wayland::compositor::get_parent(surface).is_some();
    let dpi = state.options.dpi;
    let mut commit: Option<Committed> = None;
    smithay::wayland::compositor::with_states(surface, |states| {
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        let Some(BufferAssignment::NewBuffer(buffer)) = attrs.current().buffer.as_ref() else {
            return;
        };
        let buffer = buffer.clone();
        if parented {
            buffer.release();
            return;
        }
        if let Some(dmabuf) = dmabuf_of(&buffer) {
            let size = dmabuf.size();
            if size.w <= 0 || size.h <= 0 || dmabuf.y_inverted() {
                log::warn!(
                    "a committed dmabuf is {}x{} and inverted: {}, which is no picture",
                    size.w,
                    size.h,
                    dmabuf.y_inverted()
                );
                attrs.current().buffer = None;
                buffer.release();
                return;
            }
            // Taken out of the surface's state, so a later commit cannot release the buffer
            // this frame holds: it goes back to the client when the encoder is done with it.
            attrs.current().buffer = None;
            let viewport = *states.cached_state.get::<ViewportCachedState>().current();
            commit = Some(Committed {
                pixels: Pixels::Dmabuf { dmabuf },
                size: placed_size((size.w, size.h), viewport.size(), dpi),
                buffer: Some(buffer),
            });
            return;
        }
        let mut pixels = Vec::new();
        match map_rgba(&buffer, &mut pixels) {
            Ok(size) => {
                commit = Some(Committed {
                    pixels: Pixels::Inline { pixels },
                    size,
                    buffer: Some(buffer),
                });
            }
            Err(e) => log::warn!("a committed buffer could not be read: {e}"),
        }
    });
    let Some(commit) = commit else {
        // No buffer in this commit, or one that could not be held: it was a
        // state change rather than a picture, and there is nothing to say.
        return;
    };
    log::debug!("holding a commit from a surface whose window is not built yet");
    state.pending_commits.insert(surface.clone(), commit);
}

#[cfg_attr(feature = "tracy", tracing::instrument(name = "wayland.commit_into", skip_all, fields(surface = ?surface.id())))]
fn commit_into(win: &crate::window::Window, surface: &WlSurface, dpi: f64) {
    let mut frame = None;
    smithay::wayland::compositor::with_states(surface, |states| {
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        // Taken out of the surface's state, not merely copied from it. Smithay's `merge_into`
        // releases whatever buffer it replaces in `current`, and `apply_state` does that
        // before this handler runs — so a buffer left in place is released one commit later,
        // which is the eager release this exists to withhold.
        let attached = match attrs.current().buffer.as_ref() {
            Some(BufferAssignment::NewBuffer(buffer)) => Some(buffer.clone()),
            Some(BufferAssignment::Removed) | None => None,
        };
        let Some(attached) = attached else { return };

        // A dmabuf is the picture itself, taken out of the surface's state so smithay does
        // not release it: the buffer is held here until the encoder is done, which is what
        // makes the client's rate the encode's rather than its own.
        if let Some(dmabuf) = dmabuf_of(&attached) {
            let size = dmabuf.size();
            if size.w <= 0 || size.h <= 0 || dmabuf.y_inverted() {
                log::warn!(
                    "a committed dmabuf is {}x{} and inverted: {}, which is no picture",
                    size.w,
                    size.h,
                    dmabuf.y_inverted()
                );
                attrs.current().buffer = None;
                attached.release();
                return;
            }
            attrs.current().buffer = None;
            let viewport = *states.cached_state.get::<ViewportCachedState>().current();
            let placed = placed_size((size.w, size.h), viewport.size(), dpi);
            frame = Some(Committed {
                pixels: Pixels::Dmabuf { dmabuf },
                size: placed,
                buffer: Some(attached),
            });
            return;
        }

        // Mapped at the size the client drew, which is the only size it has: nothing here
        // chooses it, and the picture is placed by the pane rather than stretched by this side.
        let mut pixels = Vec::new();
        match map_rgba(&attached, &mut pixels) {
            Ok(size) => {
                attrs.current().buffer = None;
                frame = Some(Committed {
                    pixels: Pixels::Inline { pixels },
                    size,
                    buffer: Some(attached),
                });
            }
            Err(e) => log::warn!("a committed buffer could not be read: {e}"),
        }
    });

    // Offered to the window, which releases whatever frame this replaces: a picture drawn
    // again before the one before it was sent is a buffer its client is waiting on.
    if let Some(frame) = frame {
        win.commit(frame);
    }
}
