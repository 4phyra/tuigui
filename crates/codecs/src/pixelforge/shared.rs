//! What both halves need: the device, the errors, the colour conversion, and
//! the import of a capture's dma-buf.
//!
//! `TryFrom<&Dmabuf> for pixelforge::DmaBuf` is not a thing Rust allows: both
//! types are foreign here, and an impl needs one of its types to be local. The
//! local one is [`Imported`], which is the descriptor and nothing else — so
//! `Imported::try_from(dmabuf)` is the conversion, and an import takes
//! `&buffer.0`.

use std::os::fd::AsRawFd;

use pixelforge::{
    Codec, DmaBuf, DmaBufPlane, PixelForgeError, VideoContext, VideoContextBuilder,
};
use smithay::backend::allocator::Buffer as _;
use yuv::{
    bgra_to_yuv_nv12, YuvBiPlanarImageMut, YuvChromaSubsampling, YuvConversionMode, YuvRange,
    YuvStandardMatrix,
};

use crate::{CodecId, Dmabuf, Error};

/// What the session asked the GPU for, as [`Error::HardwareUnavailable`] names it.
fn tried(codec: CodecId) -> &'static str {
    match codec {
        CodecId::PyroWave => "PyroWave compute shaders",
        CodecId::Av1 => "Vulkan Video (AV1)",
        _ => "Vulkan Video (H264)",
    }
}

/// The context an encoder runs on, with the request that must hold for it.
pub(crate) fn encoder_context(codec: CodecId) -> Result<VideoContext, Error> {
    let builder = VideoContextBuilder::new().app_name("tuigui");
    let built = match codec {
        CodecId::PyroWave => builder.require_pyrowave(),
        _ => builder.require_encode(Codec::H264),
    }
    .build();
    built.map_err(|e| hardware_unavailable("encoder", tried(codec), e))
}

/// The context a decoder runs on, with the request that must hold for it.
pub(crate) fn decoder_context(codec: CodecId) -> Result<VideoContext, Error> {
    let builder = VideoContextBuilder::new().app_name("tuigui");
    let built = match codec {
        CodecId::PyroWave => builder.require_pyrowave(),
        _ => builder.require_decode(Codec::H264),
    }
    .build();
    built.map_err(|e| hardware_unavailable("decoder", tried(codec), e))
}

/// The designed failure: this machine has no path for the codec.
pub(crate) fn hardware_unavailable(direction: &'static str, tried: &str, error: PixelForgeError) -> Error {
    Error::HardwareUnavailable {
        direction,
        tried: tried.into(),
        reason: error.to_string(),
    }
}

/// An encode failure at a known size, as the error the caller sees.
pub(crate) fn encode_error<E>(width: u32, height: u32) -> impl FnOnce(E) -> Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    move |e| Error::Encode {
        width,
        height,
        source: Box::new(e),
    }
}

/// `size` rounded up to the even dimension 4:2:0 needs.
pub(crate) fn aligned(size: u32) -> u32 {
    size + size % 2
}

/// B,G,R,A pixels as one tightly packed NV12 buffer at the codec's size.
///
/// The codecs differ in what their streams signal: H.264 writes full-range
/// BT.601, PyroWave limited-range BT.709. Everything else is the same call.
pub(crate) fn nv12(
    bgra: &[u8],
    width: u32,
    height: u32,
    range: YuvRange,
    matrix: YuvStandardMatrix,
) -> Result<Vec<u8>, Error> {
    let (coded_width, coded_height) = (aligned(width), aligned(height));
    let padded;
    let source = if (coded_width, coded_height) == (width, height) {
        bgra
    } else {
        padded = pad_bgra(bgra, width, height, coded_width, coded_height);
        &padded[..]
    };
    let mut image =
        YuvBiPlanarImageMut::alloc(coded_width, coded_height, YuvChromaSubsampling::Yuv420);
    bgra_to_yuv_nv12(
        &mut image,
        source,
        coded_width * 4,
        range,
        matrix,
        YuvConversionMode::Balanced,
    )
    .map_err(|e| Error::Conversion(e.to_string()))?;
    let planes = image.to_fixed();
    let mut out = Vec::with_capacity(planes.y_plane.len() + planes.uv_plane.len());
    out.extend_from_slice(planes.y_plane);
    out.extend_from_slice(planes.uv_plane);
    Ok(out)
}

/// `bgra` padded to the coded even size by repeating the last column and row.
fn pad_bgra(bgra: &[u8], width: u32, height: u32, coded_width: u32, coded_height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (coded_width as usize, coded_height as usize);
    let mut out = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        let source = &bgra[y.min(h - 1) * w * 4..][..w * 4];
        let row = &mut out[y * cw * 4..][..cw * 4];
        row[..w * 4].copy_from_slice(source);
        for x in w..cw {
            row[x * 4..][..4].copy_from_slice(&source[(w - 1) * 4..][..4]);
        }
    }
    out
}

/// A capture's dmabuf in the one-buffer shape Vulkan imports by.
pub(crate) struct Imported(pub(crate) DmaBuf);

impl TryFrom<&Dmabuf> for Imported {
    type Error = Error;

    /// The descriptor: every plane's geometry, and the first plane's fd.
    ///
    /// # Errors
    ///
    /// Fails when the picture has no planes, when two planes are separate
    /// buffers, or when a plane's fd cannot be statted or duplicated.
    fn try_from(dmabuf: &Dmabuf) -> Result<Self, Error> {
        let size = dmabuf.size();
        let (width, height) = (size.w as u32, size.h as u32);
        let mut fd = None;
        let mut identity = None;
        let mut planes = Vec::with_capacity(dmabuf.num_planes());
        for ((handle, offset), stride) in dmabuf
            .handles()
            .zip(dmabuf.offsets())
            .zip(dmabuf.strides())
        {
            let this = device_and_inode(handle.as_raw_fd())
                .map_err(|e| unsupported(dmabuf, &format!("cannot stat a plane: {e}")))?;
            match identity {
                None => {
                    identity = Some(this);
                    fd = Some(handle.try_clone_to_owned().map_err(|e| Error::Encode {
                        width,
                        height,
                        source: Box::new(e),
                    })?);
                }
                Some(first) if first != this => {
                    return Err(unsupported(
                        dmabuf,
                        "the planes are separate buffers, and import takes one",
                    ));
                }
                Some(_) => {}
            }
            planes.push(DmaBufPlane {
                offset: u64::from(offset),
                stride: u64::from(stride),
            });
        }
        let Some(fd) = fd else {
            return Err(unsupported(dmabuf, "a picture with no planes"));
        };
        let format = dmabuf.format();
        Ok(Self(DmaBuf {
            fd,
            width,
            height,
            format: format.code as u32,
            modifier: u64::from(format.modifier),
            planes,
        }))
    }
}

/// The device and inode a descriptor names, which two handles on one buffer
/// share.
fn device_and_inode(fd: std::os::fd::RawFd) -> std::io::Result<(u64, u64)> {
    use std::os::fd::BorrowedFd;

    // SAFETY: `fd` is the caller's, borrowed for this call only.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let stat = rustix::fs::fstat(borrowed)?;
    Ok((stat.st_dev, stat.st_ino))
}

/// A dmabuf this build has no import for, described as it arrived.
pub(crate) fn unsupported(dmabuf: &Dmabuf, reason: &str) -> Error {
    let format = dmabuf.format();
    let size = dmabuf.size();
    Error::UnsupportedDmabuf(format!(
        "{} ({:?}) at {}x{} with {} plane(s): {reason}",
        format.code,
        format.modifier,
        size.w,
        size.h,
        dmabuf.num_planes()
    ))
}
