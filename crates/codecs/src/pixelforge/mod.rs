//! The video codecs' Vulkan side: one encoder and one decoder, whichever codec a
//! session announced.
//!
//! Nothing here is per-codec but the settings: AV1, H.264 and H.265 run on the video
//! engine with full-range BT.601; PyroWave runs on compute shaders with
//! limited-range BT.709 and has no keyframes, because every picture is whole.
//! Everything else — the two ways a capture arrives, the upload image, the
//! resize that starts a new stream, the download back to pixels — is the same
//! code for all three.

mod decoder;
mod encoder;
mod shared;

pub(crate) use decoder::PFDecoder;
pub(crate) use encoder::PFEncoder;
pub(crate) use shared::{decoder_context, encoder_context};
