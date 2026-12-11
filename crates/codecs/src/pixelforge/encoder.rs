//! One stream's encoder, for whichever codec the session announced.

use drm_fourcc::DrmFourcc;
use pixelforge::pyrowave::{PyroWaveChroma, PyroWaveConfig, PyroWaveEncoder};
use pixelforge::{
    BitDepth, ChromaFormat, Codec, ColorRange, ColorSpec, DmaBuf, DmaBufImage, EncodeConfig, Encoder,
    Frame as Picture, RateControl, RgbFormat, RgbSource, Source, StreamColor, VideoContext,
    YuvLayout, YuvUploader,
};

use smithay::backend::allocator::Buffer as _;

use super::shared::{aligned, encode_error, nv12, unsupported, Imported};
use crate::{CodecId, Dmabuf, Error};

/// Frames per second both streams run at.
const FRAMERATE: u32 = 90;
/// Frames between H.264 keyframes.
const GOP: u32 = 30;
/// H.264 target: 8 Mb/s.
const H264_BPS: u32 = 2 * 1000 * 1024 * 8;
/// PyroWave target: 40 Mb/s, ten times what the video codec gets. PyroWave
/// spends bits instead of looking ahead: at 4 Mb/s a full-screen picture was
/// visibly poor, and 20 Mb/s still left it soft.
const PYROWAVE_BPS: u64 = 10 * 1000 * 1024 * 8;

/// The encoder a stream holds: one arm per codec, and nothing else differs.
///
/// The arms differ in size, which clippy notes; a session builds at most two
/// of these, so one boxed allocation per arm would buy nothing.
#[allow(clippy::large_enum_variant)]
enum Engine {
    /// Vulkan Video, whose `submit` is a future.
    Video(Encoder),
    /// The compute shaders, whose `submit` is the answer.
    Shaders(PyroWaveEncoder),
}

impl Engine {
    /// Import a capture's buffer as the encoder's own image, with no copy.
    fn import(&self, buffer: &DmaBuf) -> Result<DmaBufImage, Error> {
        let imported = match self {
            Self::Video(encoder) => Encoder::import(encoder, buffer),
            Self::Shaders(encoder) => PyroWaveEncoder::import(encoder, buffer),
        };
        imported.map_err(Error::boxed)
    }

    /// Encode one picture and hand back its packet.
    fn submit(&mut self, picture: Picture<'_>) -> Result<Vec<u8>, Error> {
        match self {
            Self::Video(encoder) => {
                let future = Encoder::submit(encoder, picture).map_err(Error::boxed)?;
                let packet = pollster::block_on(future).map_err(Error::boxed)?;
                Ok(packet.data)
            }
            Self::Shaders(encoder) => PyroWaveEncoder::submit(encoder, picture)
                .map(pixelforge::pyrowave::PyroWaveFrame::into_data)
                .map_err(Error::boxed),
        }
    }

    /// Ask for the next picture to be a keyframe, where the codec has them.
    fn request_keyframe(&mut self) {
        match self {
            Self::Video(encoder) => encoder.request_idr(),
            // Every PyroWave picture is whole, so there is nothing to ask for.
            Self::Shaders(_) => {}
        }
    }

    /// The upload image for pictures copied on the CPU, at the coded size.
    fn uploader(
        &self,
        context: &VideoContext,
        width: u32,
        height: u32,
    ) -> Result<YuvUploader, Error> {
        match self {
            Self::Video(encoder) => YuvUploader::for_encoder(encoder).map_err(Error::boxed),
            Self::Shaders(_) => YuvUploader::new(
                context.clone(),
                width,
                height,
                BitDepth::Eight,
                ChromaFormat::Yuv420,
            )
            .map_err(Error::boxed),
        }
    }
}

/// One stream's encoder, for whichever codec the session announced.
pub(crate) struct PFEncoder {
    codec: CodecId,
    context: VideoContext,
    width: u32,
    height: u32,
    /// The encoder for a capture the compositor wrote, its shaders converting.
    texture: Option<Engine>,
    /// The encoder for a picture copied on the CPU, and its upload image.
    planes: Option<(Engine, YuvUploader)>,
}

impl PFEncoder {
    /// Build the encoder for a stream of `width` x `height`.
    pub(crate) fn new(codec: CodecId, context: VideoContext, width: u32, height: u32) -> Self {
        Self {
            codec,
            context,
            width,
            height,
            texture: None,
            planes: None,
        }
    }

    /// The range and matrix this codec's pictures are converted with.
    fn conversion(&self) -> (yuv::YuvRange, yuv::YuvStandardMatrix) {
        match self.codec {
            CodecId::PyroWave => (yuv::YuvRange::Limited, yuv::YuvStandardMatrix::Bt709),
            _ => (yuv::YuvRange::Full, yuv::YuvStandardMatrix::Bt601),
        }
    }

    /// The encoder for the codec, at this stream's size.
    ///
    /// `from_texture` asks for the GPU colour conversion, which a capture read
    /// as a B,G,R,A texture needs and an uploaded NV12 picture does not.
    fn open(&self, from_texture: bool) -> Result<Engine, Error> {
        let (width, height) = (aligned(self.width), aligned(self.height));
        let source = Source::Rgb(RgbSource::new(RgbFormat::BGRA, ColorSpec::Srgb));
        match self.codec {
            CodecId::PyroWave => {
                let mut config = PyroWaveConfig::new(width, height, PyroWaveChroma::Yuv420)
                    .with_bit_rate(PYROWAVE_BPS, f64::from(FRAMERATE));
                if from_texture {
                    config = config.with_source(source);
                }
                PyroWaveEncoder::new(self.context.clone(), config)
                    .map(Engine::Shaders)
                    .map_err(Error::boxed)
            }
            _ => {
                let codec = match self.codec {
                    CodecId::Av1 => Codec::AV1,
                    _ => Codec::H264,
                };
                let mut config = EncodeConfig::new(codec, width, height)
                    .with_chroma_format(ChromaFormat::Yuv420)
                    .with_bit_depth(BitDepth::Eight)
                    .with_rate_control(RateControl::Cbr {
                        bitrate: H264_BPS,
                    })
                    .with_frame_rate(FRAMERATE, 1)
                    .with_gop_size(GOP)
                    .with_b_frames(0)
                    // Full range, so nothing is clipped on the way out; the
                    // decoder reads the same values back.
                    .with_color(StreamColor::Sdr {
                        range: ColorRange::Full,
                    });
                if from_texture {
                    config = config.with_source(source);
                }
                Encoder::new(self.context.clone(), config)
                    .map(Engine::Video)
                    .map_err(Error::boxed)
            }
        }
    }

    /// Whether this codec reads a dma-buf as planes rather than a texture.
    ///
    /// `None` is a format this encoder does not import at all.
    fn as_planes(&self, code: DrmFourcc) -> Option<bool> {
        match code {
            DrmFourcc::Argb8888 | DrmFourcc::Xrgb8888 => Some(false),
            DrmFourcc::Nv12 => match self.codec {
                CodecId::PyroWave => None,
                _ => Some(true),
            },
            _ => None,
        }
    }

    /// The encoder for one of the two ways, built on first use.
    fn engine(&mut self, planes: bool) -> Result<&mut Engine, Error> {
        let (width, height) = (self.width, self.height);
        if planes {
            if self.planes.is_none() {
                let engine = self.open(false)?;
                let uploader = engine.uploader(&self.context, width, height)?;
                self.planes = Some((engine, uploader));
            }
            self.planes
                .as_mut()
                .map(|(engine, _)| engine)
                .ok_or_else(|| not_built(width, height))
        } else {
            if self.texture.is_none() {
                self.texture = Some(self.open(true)?);
            }
            self.texture.as_mut().ok_or_else(|| not_built(width, height))
        }
    }

    /// A stream describes pictures of one size; a resized window is a new one.
    fn resized(&mut self, width: u32, height: u32) {
        if (width, height) != (self.width, self.height) {
            *self = Self::new(self.codec, self.context.clone(), width, height);
        }
    }

    /// The encoder a copied picture goes into, and its upload image.
    ///
    /// Both halves are borrowed at once, which is why this is a method and not
    /// two calls: the picture borrows the image while the encoder reads it.
    fn planes_encoder(&mut self) -> Result<(&mut Engine, &mut YuvUploader), Error> {
        let (width, height) = (self.width, self.height);
        if self.planes.is_none() {
            let engine = self.open(false)?;
            let uploader = engine.uploader(&self.context, width, height)?;
            self.planes = Some((engine, uploader));
        }
        match self.planes.as_mut() {
            Some((engine, uploader)) => Ok((engine, uploader)),
            None => Err(not_built(width, height)),
        }
    }

    /// Encode a picture this side copied out of an shm buffer.
    fn encode_pixels(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        force_keyframe: bool,
    ) -> Result<Vec<u8>, Error> {
        assert!(
            bgra.len() == width as usize * height as usize * 4,
            "a capture is {}x{} B,G,R,A, and this one is {} bytes",
            width,
            height,
            bgra.len()
        );
        self.resized(width, height);
        let (range, matrix) = self.conversion();
        let planes =
            nv12(bgra, width, height, range, matrix).map_err(encode_error(width, height))?;
        let (engine, uploader) = self.planes_encoder()?;
        uploader
            .upload(YuvLayout::Nv12, &planes)
            .map_err(encode_error(width, height))?;
        if force_keyframe {
            engine.request_keyframe();
        }
        let picture = Picture::image(uploader.source());
        engine.submit(picture)
    }

    /// Encode a dma-buf the client's GPU wrote, with no copy.
    fn encode_dmabuf(&mut self, dmabuf: &Dmabuf, force_keyframe: bool) -> Result<Vec<u8>, Error> {
        let size = dmabuf.size();
        let (width, height) = (size.w as u32, size.h as u32);
        if width == 0 || height == 0 {
            return Err(unsupported(dmabuf, "a picture with no pixels"));
        }
        self.resized(width, height);
        let planes = self.as_planes(dmabuf.format().code).ok_or_else(|| {
            unsupported(
                dmabuf,
                &format!(
                    "{:?} is not a format this encoder imports",
                    dmabuf.format().code
                ),
            )
        })?;
        let buffer = Imported::try_from(dmabuf)?;
        let engine = self.engine(planes)?;
        let imported = engine.import(&buffer.0)?;
        if force_keyframe {
            engine.request_keyframe();
        }
        engine.submit(Picture::external(&imported))
    }
}

/// The encoder or upload image that should have been built.
fn not_built(width: u32, height: u32) -> Error {
    Error::Encode {
        width,
        height,
        source: Box::new(std::io::Error::other("the encoder was not built")),
    }
}

impl crate::Encoder for PFEncoder {
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "codec.encode", skip_all)
    )]
    fn encode(&mut self, frame: &wire::Frame, force_keyframe: bool) -> Result<Vec<u8>, Error> {
        match frame {
            wire::Frame::Pixels {
                pixels,
                width,
                height,
            } => self.encode_pixels(pixels, *width, *height, force_keyframe),
            wire::Frame::Dmabuf { dmabuf } => self.encode_dmabuf(dmabuf, force_keyframe),
        }
    }
}
