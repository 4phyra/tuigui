//! One captured picture, in either form a codec can take.
//!
//! Shared rather than left to the capture backend: the session produces it, the gui's
//! encoder consumes it, and a third party that speaks a codec of its own only has to
//! understand these two shapes. A dmabuf is smithay's own [`Dmabuf`] — the type its
//! linux-dmabuf handler already stores — so a codec never depends on the session's protocol
//! plumbing, and no second spelling of an fd, an offset and a stride exists to drift from the
//! one smithay built.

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

/// A picture already on the CPU: R, G, B, A at the size the client drew.
#[derive(Clone, Debug)]
pub struct Pixels {
    /// The bytes, one R, G, B, A pixel after another.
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

    /// `frame` as RGBA bytes: a picture already on the CPU is itself, and a GPU buffer is read
    /// at the size the client declared.
    fn try_from(frame: Frame) -> Result<Self, std::io::Error> {
        use smithay::backend::allocator::{Buffer as _, Fourcc};

        match frame {
            Frame::Pixels(pixels) => Ok(pixels),
            #[cfg(target_os = "linux")]
            Frame::Dmabuf { dmabuf, dst_size } => {
                let refused = |source: &dyn std::fmt::Display| {
                    std::io::Error::other(format!("the frame's dmabuf could not be read: {source}"))
                };
                let allocation = dmabuf.size();
                let allocation_width = u32::try_from(allocation.w).map_err(|e| refused(&e))?;
                let allocation_height = u32::try_from(allocation.h).map_err(|e| refused(&e))?;
                let width = dst_size.0.min(allocation_width);
                let height = dst_size.1.min(allocation_height);
                if width == 0 || height == 0 {
                    return Err(refused(&"a picture with no pixels"));
                }
                let code = dmabuf.format().code;
                let pixels = match code {
                    Fourcc::Argb8888 | Fourcc::Xrgb8888 => {
                        let planes = dmabuf
                            .handles()
                            .zip(dmabuf.offsets())
                            .zip(dmabuf.strides())
                            .map(|((fd, offset), stride)| {
                                rustix::io::dup(fd)
                                    .map(|fd| wlr_capture::wl::DmabufPlane { fd, offset, stride })
                                    .map_err(|e| refused(&e))
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        let frame = wlr_capture::wl::DmabufFrame {
                            planes,
                            width,
                            height,
                            fourcc: code as u32,
                            modifier: u64::from(dmabuf.format().modifier),
                        };
                        wlr_capture::gl::GpuReadback::new()
                            .and_then(|mut readback| readback.readback(frame))
                            .map_err(|e| refused(&e))?
                            .rgba
                    }
                    Fourcc::Nv12 => {
                        let offsets: Vec<u32> = dmabuf.offsets().collect();
                        let strides: Vec<u32> = dmabuf.strides().collect();
                        let fds: Vec<std::os::fd::BorrowedFd<'_>> = dmabuf.handles().collect();
                        let plane = |index: usize| -> Result<_, std::io::Error> {
                            let fd = *fds
                                .get(index)
                                .ok_or_else(|| refused(&"a plane without a buffer"))?;
                            let offset = *offsets
                                .get(index)
                                .ok_or_else(|| refused(&"a plane without an offset"))?;
                            let stride = *strides
                                .get(index)
                                .ok_or_else(|| refused(&"a plane without a stride"))?;
                            let own = rustix::io::dup(fd).map_err(|e| refused(&e))?;
                            let mapped = dma_buf::DmaBuf::from(own)
                                .memory_map()
                                .map_err(|e| refused(&e))?;
                            Ok((mapped, offset, stride))
                        };
                        let (luma, luma_offset, luma_stride) = plane(0)?;
                        let (chroma, chroma_offset, chroma_stride) = plane(1)?;
                        luma.read(
                            |y, _: Option<()>| {
                                chroma
                                    .read(
                                        |uv, _: Option<()>| {
                                            let mut rgba =
                                                vec![0u8; width as usize * height as usize * 4];
                                            let image = yuv::YuvBiPlanarImage {
                                                y_plane: y
                                                    .get(luma_offset as usize..)
                                                    .ok_or("a luma past its plane")?,
                                                y_stride: luma_stride,
                                                uv_plane: uv
                                                    .get(chroma_offset as usize..)
                                                    .ok_or("a chroma past its plane")?,
                                                uv_stride: chroma_stride,
                                                width,
                                                height,
                                            };
                                            yuv::yuv_nv12_to_rgba(
                                                &image,
                                                &mut rgba,
                                                width * 4,
                                                yuv::YuvRange::Limited,
                                                yuv::YuvStandardMatrix::Bt601,
                                                yuv::YuvConversionMode::Balanced,
                                            )
                                            .map_err(
                                                |e| Box::new(e) as Box<dyn std::error::Error>,
                                            )?;
                                            Ok(rgba)
                                        },
                                        None,
                                    )
                                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
                            },
                            None,
                        )
                        .map_err(|e| refused(&e))?
                    }
                    other => {
                        return Err(refused(&format!(
                            "{other} is not a format this session advertises"
                        )));
                    }
                };
                Ok(Pixels {
                    pixels,
                    width,
                    height,
                })
            }
        }
    }
}
