//! JPEG, as one encoder and one decoder.
//!
//! The codec is libjpeg-turbo via the `turbojpeg` crate: SIMD, linked through
//! pkg-config against the dev shell's library, the same pair the project
//! streamed with before the AV1 path existed.
//!
//! A JPEG has no stream history: every frame is a complete picture on its own,
//! so nothing is kept between frames and a keyframe request means nothing.
//! What crosses the wire is one picture per frame, and what arrives back is
//! exactly that picture.

use drm_fourcc::{DrmFourcc, DrmModifier};
use turbojpeg::{decompress, PixelFormat};

use crate::{Dmabuf, Error, Frame};

/// JPEG quality for a captured window.
///
/// The same value the video path uses, and for the same reason: these pixels are on their
/// way to a grid of terminal cells, where legibility is bought long before fidelity is.
const QUALITY: i32 = 80;

/// Encode B,G,R,A pixels into a JPEG picture.
pub struct Encoder {
    inner: turbojpeg::Compressor,
}

impl Encoder {
    /// Build the encoder.
    ///
    /// # Errors
    ///
    /// Fails when libjpeg-turbo cannot be reached, which a linked build does
    /// not do.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new() -> Result<Self, Error> {
        let mut inner = turbojpeg::Compressor::new().map_err(Error::boxed)?;
        inner.set_quality(QUALITY).map_err(Error::boxed)?;
        Ok(Self { inner })
    }
}

impl crate::Encoder for Encoder {
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "codec.encode", skip_all)
    )]
    fn encode(&mut self, frame: &wire::Frame, _force_keyframe: bool) -> Result<Vec<u8>, Error> {
        match frame {
            wire::Frame::Pixels {
                pixels,
                width,
                height,
            } => self.encode_pixels(pixels, *width, *height),
            // A JPEG is CPU work by nature: the linear plane is mapped and copied, and the
            // ordinary encode does the rest.
            wire::Frame::Dmabuf { dmabuf, .. } => self.encode_dmabuf(dmabuf),
        }
    }
}

impl Encoder {
    /// Encode B,G,R,A pixels this side copied out of an shm buffer.
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "codec.encode", skip_all)
    )]
    fn encode_pixels(&mut self, bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
        assert!(
            bgra.len() == width as usize * height as usize * 4,
            "a capture is {}x{}x4 B,G,R,A, and this one is {} bytes",
            width,
            height,
            bgra.len()
        );
        // The capture's own layout: B, G, R and a fourth byte the encoder
        // ignores, so a frame is handed over as it was captured.
        self.inner
            .compress_to_vec(turbojpeg::Image {
                pixels: bgra,
                width: width as usize,
                pitch: width as usize * 4,
                height: height as usize,
                format: PixelFormat::BGRX,
            })
            .map_err(|e| Error::Encode {
                width,
                height,
                source: Box::new(e),
            })
    }

    /// A JPEG is a still picture, so there is no GPU to hand the frame to: the
    /// linear plane is mapped and copied into a dense B,G,R,A picture, and the
    /// ordinary encode does the work. This is the codec's nature, not a
    /// fallback from a path that exists.
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "codec.encode_dmabuf", skip_all)
    )]
    fn encode_dmabuf(&mut self, frame: &Dmabuf) -> Result<Vec<u8>, Error> {
        use smithay::backend::allocator::Buffer as _;
        let size = frame.size();
        let (width, height) = (size.w as u32, size.h as u32);
        let format = frame.format();
        if width == 0 || height == 0 {
            return Err(Error::UnsupportedDmabuf(format!(
                "{} at {width}x{height} is a picture with no pixels",
                format.code
            )));
        }
        if !matches!(format.code, DrmFourcc::Argb8888 | DrmFourcc::Xrgb8888) {
            return Err(Error::UnsupportedDmabuf(format!(
                "{} is not a B,G,R,A dmabuf",
                format.code
            )));
        }
        if format.modifier != DrmModifier::Linear {
            return Err(Error::UnsupportedDmabuf(format!(
                "a {:?} dmabuf cannot be read on the CPU",
                format.modifier
            )));
        }
        let planes = frame.num_planes();
        if planes != 1 {
            return Err(Error::UnsupportedDmabuf(format!(
                "{} has {planes} planes, and a B,G,R,A picture is one",
                format.code
            )));
        }
        let unmeasured = || Error::UnsupportedDmabuf("a plane without geometry".into());
        let fd = frame.handles().next().ok_or_else(unmeasured)?;
        let offset = frame.offsets().next().ok_or_else(unmeasured)?;
        let stride = frame.strides().next().ok_or_else(unmeasured)?;
        let row = width as usize * 4;
        if (stride as usize) < row {
            return Err(Error::UnsupportedDmabuf(format!(
                "a stride of {stride} does not hold a {width} pixel row"
            )));
        }
        let end = (stride as usize)
            .checked_mul(height as usize)
            .and_then(|bytes| bytes.checked_add(offset as usize))
            .ok_or_else(|| Error::UnsupportedDmabuf("the plane's size overflows".into()))?;
        // SAFETY: the fd is this description's, the mapping is read-only, and
        // the slice below covers exactly the bytes the plane's geometry names.
        let map = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                end,
                rustix::mm::ProtFlags::READ,
                rustix::mm::MapFlags::SHARED,
                fd,
                0,
            )
        }
        .map_err(|e| Error::Encode {
            width,
            height,
            source: Box::new(e),
        })?;
        let mut bgra = vec![0u8; row * height as usize];
        for row_no in 0..height as usize {
            let from = offset as usize + row_no * stride as usize;
            // SAFETY: `from + row` is within `end`, the mapping's length, and
            // `bgra` has exactly `row` bytes for this row.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (map as *const u8).add(from),
                    bgra[row_no * row..].as_mut_ptr(),
                    row,
                );
            }
        }
        // SAFETY: the mapping is this call's, and nothing borrows it any more.
        unsafe { rustix::mm::munmap(map, end) }.map_err(|e| Error::Encode {
            width,
            height,
            source: Box::new(e),
        })?;
        self.encode_pixels(&bgra, width, height)
    }
}

/// Decode a JPEG picture back into pixels.
///
/// Nothing is kept between pictures: a JPEG carries its whole shape, and the
/// free function is the whole of the decode.
pub struct Decoder;

impl Decoder {
    /// Build the decoder.
    ///
    /// # Errors
    ///
    /// Fails when libjpeg-turbo cannot be reached, which a linked build does
    /// not do.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new() -> Result<Self, Error> {
        Ok(Self)
    }
}

impl Default for Decoder {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn default() -> Self {
        Self::new().expect("a JPEG decoder")
    }
}

impl crate::Decoder for Decoder {
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "codec.decode", skip_all)
    )]
    fn decode(&mut self, stream: &[u8]) -> Result<Option<Frame>, Error> {
        let image = decompress(stream, PixelFormat::RGB).map_err(|e| Error::Decode {
            len: stream.len(),
            source: Box::new(e),
        })?;
        Ok(Some(Frame {
            width: image.width as u32,
            height: image.height as u32,
            rgb: image.pixels,
        }))
    }
}
