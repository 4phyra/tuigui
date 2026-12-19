//! `codecs` — the codec pair a session streams with.
//!
//! The client encodes, the server decodes, and the two halves agree on the
//! codec by sharing this crate rather than by documenting one. Which codec
//! that is sits behind [`Encoder`] and [`Decoder`]: the traits say what a
//! session needs of a codec — bytes in, pixels out, pixels in, bytes out —
//! and nothing outside this crate may assume which one answers.
//!
//! A codec has state, and the state is the only thing a caller keeps: one
//! encoder for a session, one decoder for a session, both built once. What
//! crosses the wire is whatever [`Encoder`] produced, and a decoder that
//! cannot follow it is rebuilt from a fresh keyframe rather than from its
//! own history.
//!
//! The video codecs are hardware-only: H.264 runs on the GPU's video engine
//! through Vulkan Video, and PyroWave runs on its compute shaders. There is
//! no software video codec compiled in, linked in, or called — tests
//! included. A machine with no path for the chosen codec fails loudly and
//! names `--jpeg`; JPEG is the codec that needs nothing but a CPU.
//!
//! AV1 is not carried by this build: its Vulkan decode path is refused by
//! drivers that do not decode into the DPB image itself (AMD's, among
//! others), so a session that asked for it would fail rather than stream.

pub mod jpeg;
mod pixelforge;
pub mod png;

/// The codec a session streams with, and the frame a capture hands it: both live in
/// `wire`, because the two halves of a session share them.
pub use wire::{CodecId, Dmabuf};

/// Let Intel's Mesa ANV driver expose its Vulkan Video queues.
///
/// ANV hides the video extensions unless `ANV_DEBUG` opts into them. Other
/// drivers ignore the variable.
pub fn enable_intel_vulkan_video() {
    std::env::set_var("ANV_DEBUG", "video-decode,video-encode");
}

/// Encode one captured picture into a stream the wire can carry.
///
/// `Send` because an encoder outlives the thread that built it: it is made where
/// the session is and then lives beside the window whose frames it encodes.
pub trait Encoder: Send {
    /// Encode one frame — pixels this side copied, or the client's own GPU buffer — and
    /// return the bytes to send: headers before the first picture, pictures after that.
    ///
    /// One entry point because a caller should not have to know which form a capture
    /// arrived in. Empty output is not an error and not a frame: a codec may hold a frame
    /// back while it looks ahead, and a caller that got nothing has nothing to send.
    /// `force_keyframe` asks the next frame to be one the decoder can start from, which is
    /// the only answer to a decoder that lost its state.
    fn encode(&mut self, frame: &wire::Frame, force_keyframe: bool) -> Result<Vec<u8>, Error>;

    /// Set the encoder's target bitrate, in bits per second.
    ///
    /// Called when the link's estimated capacity changes: the pictures encoded
    /// from now on follow the new target, without a keyframe. A codec with no
    /// bitrate control of its own ignores this.
    fn set_bitrate(&mut self, _bits_per_second: u64) -> Result<(), Error> {
        Ok(())
    }
}

/// Decode what an [`Encoder`] produced, back into pixels, one frame at a time.
///
/// `Send`, because a session that owns one is a task of its own: every attached client runs
/// beside the others, and a decoder that could not cross a thread would pin a whole client to
/// whichever thread happened to dial it.
pub trait Decoder: Send {
    /// Decode one stretch of the stream, and return the pixels of the frame
    /// that came due, as R,G,B at the frame's own size.
    ///
    /// `None` is not an error and not the end: a stream opens with headers
    /// that produce no picture, and a codec may hold a frame back for
    /// reference. A caller that got nothing has nothing to show yet.
    fn decode(&mut self, stream: &[u8]) -> Result<Option<Frame>, Error>;
}

/// Building the halves for the codec a session announced.
///
/// A trait rather than an inherent method because the id lives in `wire`: this crate is
/// the one that knows which implementations exist, and a third-party codec reaches it the
/// same way.
pub trait CodecExt: Sized {
    /// Build the decoder for this codec, which the server keeps for the session.
    ///
    /// # Errors
    ///
    /// Fails for a codec this build does not carry, which the server's to report.
    fn to_decoder(self) -> Result<Box<dyn Decoder>, Error>;

    /// Build the encoder for this codec, which the client keeps for the session.
    ///
    /// `size` is what the session draws at, which the video codecs need up
    /// front.
    ///
    /// # Errors
    ///
    /// Fails for a codec this build does not carry, or one that refuses the size.
    fn to_encoder(self, size: (u32, u32)) -> Result<Box<dyn Encoder>, Error>;
}

impl CodecExt for CodecId {
    /// Build the decoder for the codec the client announced, which the server
    /// keeps for the session.
    ///
    /// # Errors
    ///
    /// Fails for a codec this build does not carry, which is the server's to
    /// report back as an [`wire::message::Message::Error`] rather than a guess.
    /// Build the decoder for the codec the client announced, which the server
    /// keeps for the session.
    ///
    /// # Errors
    ///
    /// Fails for a codec this build does not carry, which is the server's to
    /// report back as an [`wire::message::Message::Error`] rather than a guess.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn to_decoder(self) -> Result<Box<dyn Decoder>, Error> {
        match self {
            // Self::Av1 => Err(Error::Unsupported(self)),
            //   https://github.com/hgaiser/pixelforge/issues/70
            Self::H264 | Self::H265 | Self::PyroWave => Ok(Box::new(pixelforge::PFDecoder::new(
                self,
                pixelforge::decoder_context(self)?,
            )?)),
            Self::Jpeg => Ok(Box::new(jpeg::Decoder::new()?)),
        }
    }

    /// Build the encoder for the codec the client streams with, which it keeps for
    /// the session: one encoder, because its state is the stream.
    ///
    /// `size` is what the session draws at, which AV1 needs up front: its
    /// sequence header describes a picture of one size.
    ///
    /// # Errors
    ///
    /// Fails for a codec this build does not carry, or one that refuses the size.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn to_encoder(self, size: (u32, u32)) -> Result<Box<dyn Encoder>, Error> {
        match self {
            // Self::Av1 => Err(Error::Unsupported(self)),
            //   https://github.com/hgaiser/pixelforge/issues/70
            Self::H264 | Self::H265 | Self::PyroWave => {
                let context = pixelforge::encoder_context(self)?;
                Ok(Box::new(pixelforge::PFEncoder::new(
                    self, context, size.0, size.1,
                )))
            }
            Self::Jpeg => Ok(Box::new(jpeg::Encoder::new()?)),
        }
    }
}

/// One decoded frame: R,G,B pixels at a size.
///
/// Tight and row-major, because a decoder that gives a stride makes the caller
/// carry the stride, and every consumer here paints whole frames.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// `width * height * 3` bytes of R, G, B.
    pub rgb: Vec<u8>,
}

impl Frame {
    /// A frame of one solid color, for callers that have no picture yet but
    /// need pixels.
    ///
    /// Exists for the debug path that paints without a codec, which wants the
    /// same shape a real decode produces.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn solid(width: u32, height: u32, (r, g, b): (u8, u8, u8)) -> Self {
        Self {
            width,
            height,
            rgb: {
                let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
                for _ in 0..width as usize * height as usize {
                    rgb.extend_from_slice(&[r, g, b]);
                }
                rgb
            },
        }
    }
}

impl std::fmt::Debug for Frame {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("rgb", &self.rgb.len())
            .finish()
    }
}

/// What can go wrong with a codec, as one type for both halves.
///
/// A caller cannot fix a codec error; what it does with one is decided by
/// whose side it is on, and the type exists so that decision is a match arm
/// rather than a string comparison. Each codec's own error travels as the
/// source, so its wording is not lost.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The encoder refused a frame.
    #[error("encoding a {width}x{height} frame: {source}")]
    Encode {
        width: u32,
        height: u32,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// The decoder refused a stretch of stream.
    #[error("decoding {len} bytes of stream: {source}")]
    Decode {
        len: usize,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// The codec itself could not be built.
    #[error("the codec could not be built: {0}")]
    Build(Box<dyn std::error::Error + Send + Sync>),

    /// The encoder refused a new bitrate.
    #[error("setting the encoder's bitrate to {bits_per_second} bits/s: {source}")]
    RateControl {
        bits_per_second: u64,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// A codec this build does not carry was asked for.
    #[error("the {0:?} codec is not implemented")]
    Unsupported(CodecId),

    /// A dmabuf this encoder cannot take, described exactly as it arrived.
    ///
    /// This is not a codec failure: it is a layout the encoder has no import for,
    /// and the description is what makes that legible instead of a black frame.
    #[error("this encoder cannot take the dmabuf: {0}")]
    UnsupportedDmabuf(String),

    /// No hardware AV1 path for one half of the pair.
    ///
    /// This is the designed failure on a machine without a hardware codec,
    /// not a bug: the error says which direction failed, what was tried, why
    /// the last candidate refused, and the escape hatch.
    #[error(
        "no hardware AV1 {direction} available (tried {tried}): {reason}; \
         pass --jpeg to stream JPEG instead"
    )]
    HardwareUnavailable {
        direction: &'static str,
        tried: String,
        reason: String,
    },

    /// A pixel conversion between the capture's colors and the codec's failed.
    #[error("converting pixels: {0}")]
    Conversion(String),
}

impl Error {
    /// A codec's own error, as the source of this one.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn boxed(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Build(Box::new(error))
    }
}
