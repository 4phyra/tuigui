//! `wp_fractional_scale_v1` on [`State`]: the pane's scale told as the fraction it is.
//!
//! `wl_output.scale` is an integer, so a scale of 1.25 arrives as 2. A client that hears
//! only that draws its interface twice as large as the output it fills, and the buffer it
//! commits is `2 / 1.25` times the pane — every frame captured from it is that much bigger
//! than the picture that is shown. The fractional protocol is the one channel that carries
//! 1.25 unchanged, so it is advertised and answered with the session's own scale.

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::fractional_scale::{self, FractionalScaleHandler};

use crate::state::State;

impl FractionalScaleHandler for State {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.options.dpi;
        with_states(&surface, |states| {
            fractional_scale::with_fractional_scale(states, |data| {
                data.set_preferred_scale(scale);
            });
        });
    }
}
