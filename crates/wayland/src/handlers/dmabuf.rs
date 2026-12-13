//! `zwp_linux_dmabuf_v1` on [`State`]: the import bookkeeping, and the acceptance.
//!
//! There is no renderer here to import into, so an import is accepted and the buffer is
//! read at commit. That is truthful only because the advertised set is exactly what the
//! encoder takes — widening it without an import test would make a rejected buffer a black
//! frame instead of an error.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};

use crate::state::State;

impl DmabufHandler for State {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.globals.dmabuf_state
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        use smithay::backend::allocator::Buffer;
        let size = dmabuf.size();
        let described = format!(
            "{}x{} {:?} with {} plane(s)",
            size.w,
            size.h,
            dmabuf.format(),
            dmabuf.num_planes(),
        );
        match notifier.successful::<Self>() {
            Ok(_buffer) => log::debug!("imported a dmabuf: {described}"),
            Err(e) => log::warn!("a client importing a {described} dmabuf is gone: {e}"),
        }
    }
}
