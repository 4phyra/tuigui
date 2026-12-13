//! One captured picture, in either form a codec can take.
//!
//! Shared rather than left to the capture backend: the session produces it, the gui's
//! encoder consumes it, and a third party that speaks a codec of its own only has to
//! understand these two shapes. A dmabuf is smithay's own [`Dmabuf`] — the type its
//! linux-dmabuf handler already stores and its renderers already import — so a codec
//! never depends on the session's protocol plumbing, and no second spelling of an fd, an
//! offset and a stride exists to drift from the one smithay built.

pub use smithay::backend::allocator::dmabuf::Dmabuf;

/// The codec a session streams with, named so both halves can agree.
///
/// Carried by [`crate::message::Message::InitStreaming`], which is the client telling the
/// server which decoder to build. It lives here with the frame the codec takes, so neither
/// side has to name the codec crate to talk about a session.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    strum::Display,
)]
pub enum CodecId {
    // Not carried: RADV advertises DPB and output images as distinct for AV1,
    // and pixelforge's decoder needs them to coincide.
    // https://github.com/hgaiser/pixelforge/issues/70
    // Av1,
    /// H.264, as an Annex B stream.
    H264,
    /// H.265/HEVC, as an Annex B stream.
    H265,
    /// PyroWave, one complete wavelet picture per frame.
    PyroWave,
    /// JPEG, one still frame per message.
    Jpeg,
}

/// One captured picture, ready for a codec.
pub enum Frame {
    /// B, G, R, A at the size the client drew, already on the CPU.
    Pixels {
        pixels: Vec<u8>,
        width: u32,
        height: u32,
    },
    /// The client's GPU buffer, described as the kernel names it.
    ///
    /// Nothing is held here beyond the buffer's own references: the permit to draw again
    /// belongs to the session that read the buffer, and it was given back when the picture
    /// was taken.
    ///
    /// `dst_size` is the window the client declared the buffer covers, in the pane's
    /// pixels -- its viewport destination. An allocation may be larger than that (a client
    /// pads, a swapchain rounds up), and the picture is the declared size, not the
    /// allocation: a padded buffer is drawn into the size it was declared for.
    Dmabuf {
        dmabuf: Dmabuf,
        dst_size: (u32, u32),
    },
}

impl Frame {
    /// The size the picture is, in pixels: the window's size, which for a padded buffer is
    /// smaller than the allocation it came from.
    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Pixels { width, height, .. } => (*width, *height),
            Self::Dmabuf { dst_size, .. } => *dst_size,
        }
    }
}
