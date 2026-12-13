//! One captured picture, in either form a codec can take.
//!
//! Shared rather than left to the capture backend: the session produces it, the gui's
//! encoder consumes it, and a third party that speaks a codec of its own only has to
//! understand these two shapes. A dmabuf is smithay's own [`Dmabuf`] — the type its
//! linux-dmabuf handler already stores and its renderers already import — so a codec
//! never depends on the session's protocol plumbing, and no second spelling of an fd, an
//! offset and a stride exists to drift from the one smithay built.

pub use smithay::backend::allocator::dmabuf::Dmabuf;

#[cfg(target_os = "linux")]
use smithay::backend::egl::native::EGLSurfacelessDisplay;
#[cfg(target_os = "linux")]
use smithay::backend::egl::{EGLContext, EGLDisplay};
#[cfg(target_os = "linux")]
use smithay::backend::renderer::gles::GlesRenderer;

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

/// A picture already on the CPU: B, G, R, A at the size the client drew.
#[derive(Clone, Debug)]
pub struct Pixels {
    /// The bytes, one B, G, R, A pixel after another.
    pub pixels: Vec<u8>,
    /// The picture's width in pixels.
    pub width: u32,
    /// The picture's height in pixels.
    pub height: u32,
}

/// One captured picture, ready for a codec.
#[derive(Clone, Debug)]
pub enum Frame {
    /// A picture the session copied out of the client's buffer.
    Pixels(Pixels),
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
    ///
    /// Linux-only, because a dmabuf is: the session that produces one is that platform's.
    #[cfg(target_os = "linux")]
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
            Self::Pixels(pixels) => (pixels.width, pixels.height),
            #[cfg(target_os = "linux")]
            Self::Dmabuf { dst_size, .. } => *dst_size,
        }
    }
}

impl TryFrom<Frame> for Pixels {
    type Error = std::io::Error;

    /// `frame` as bytes: a picture already on the CPU is itself, and a GPU buffer is read out
    /// through GL at its own size.
    ///
    /// The client's buffer is in whatever layout its driver chose; GL is what already knows how
    /// to import every modifier and convert every format, so this asks it rather than deciding
    /// here how a buffer lies. The renderer lives for the length of one read: an EGL context
    /// belongs to the thread that made it, and a read happens on the caller's thread.
    fn try_from(frame: Frame) -> Result<Self, std::io::Error> {
        use smithay::backend::renderer::{ExportMem as _, ImportDma as _};
        use smithay::utils::{Buffer as BufferCoords, Rectangle, Size};

        match frame {
            Frame::Pixels(pixels) => Ok(pixels),
            #[cfg(target_os = "linux")]
            Frame::Dmabuf { dmabuf, dst_size } => {
                let (width, height) = dst_size;
                let refused = |source: &dyn std::fmt::Display| {
                    std::io::Error::other(format!("the frame's dmabuf could not be read: {source}"))
                };
                // SAFETY: a surfaceless display has no native handle to keep alive, and the
                // display, the context and the renderer are made and used on this one thread.
                let display =
                    unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }.map_err(|e| refused(&e))?;
                let context = EGLContext::new(&display).map_err(|e| refused(&e))?;
                let mut gl = unsafe { GlesRenderer::new(context) }.map_err(|e| refused(&e))?;
                let texture = gl.import_dmabuf(&dmabuf, None).map_err(|e| refused(&e))?;
                let region = Rectangle::from_size(Size::<i32, BufferCoords>::from((
                    width as i32,
                    height as i32,
                )));
                let mapping = gl
                    .copy_texture(
                        &texture,
                        region,
                        smithay::backend::allocator::Fourcc::Argb8888,
                    )
                    .map_err(|e| refused(&e))?;
                Ok(Pixels {
                    pixels: gl.map_texture(&mapping).map_err(|e| refused(&e))?.to_vec(),
                    width,
                    height,
                })
            }
        }
    }
}
