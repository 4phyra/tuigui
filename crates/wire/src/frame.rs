//! One captured picture, in either form a codec can take.
//!
//! Shared rather than left to the capture backend: the session produces it, the gui's
//! encoder consumes it, and a third party that speaks a codec of its own only has to
//! understand these two shapes. A dmabuf is described the way DRM names it — a fourcc,
//! a modifier and planes — so a codec never depends on the session's protocol plumbing.

use std::os::fd::OwnedFd;

/// The codec a session streams with, named so both halves can agree.
///
/// Carried by [`crate::message::Message::InitStreaming`], which is the client telling the
/// server which decoder to build. It lives here with the frame the codec takes, so neither
/// side has to name the codec crate to talk about a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum CodecId {
    /// AV1, as an OBU stream.
    Av1,
    /// JPEG, one still frame per message.
    Jpeg,
}

/// One plane of a [`Dmabuf`]: an fd, and where the picture starts in it.
pub struct DmabufPlane {
    /// The plane's own fd, owned by this description so it outlives the frame.
    pub fd: OwnedFd,
    /// Where this plane's rows begin in the fd.
    pub offset: u32,
    /// How many bytes are between two rows of this plane.
    pub stride: u32,
}

/// A client's picture as the GPU holds it: no readback, no copy.
pub struct Dmabuf {
    pub width: u32,
    pub height: u32,
    pub format: drm_fourcc::DrmFourcc,
    pub modifier: drm_fourcc::DrmModifier,
    /// The planes in the order the format assigns them.
    pub planes: Vec<DmabufPlane>,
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
    /// Nothing is held here: the permit to draw again belongs to the session that read the
    /// buffer, and it was given back when the picture was taken.
    Dmabuf { dmabuf: Dmabuf },
}

impl Frame {
    /// The size the picture is, in pixels.
    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Pixels { width, height, .. } => (*width, *height),
            Self::Dmabuf { dmabuf } => (dmabuf.width, dmabuf.height),
        }
    }
}
