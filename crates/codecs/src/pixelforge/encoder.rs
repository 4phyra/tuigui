//! One stream's encoder, for whichever codec the session announced.

use drm_fourcc::DrmFourcc;
use pixelforge::pyrowave::{PyroWaveChroma, PyroWaveConfig, PyroWaveEncoder};
use pixelforge::{
    BitDepth, ChromaFormat, Codec, ColorRange, ColorSpec, ConversionPreference, DmaBuf,
    DmaBufImage, EncodeConfig, Encoder, Frame as Picture, RateControl, RgbFormat, RgbSource,
    Source, StreamColor, VideoContext, YuvLayout, YuvUploader,
};

use smithay::backend::allocator::Buffer as _;

use super::shared::{
    as_planes, conversion, encode_error, even_extent, nv12, unsupported, video_codec, Imported,
};
#[cfg(target_os = "linux")]
use crate::Dmabuf;
use crate::{CodecId, Error};

/// Frames per second both streams run at.
const FRAMERATE: u32 = 90;
/// Frames between keyframes.
const GOP: u32 = 30;
/// Target for the video codecs: 8 Mb/s.
const VIDEO_BPS: u32 = 2 * 1000 * 1024 * 8;
/// The highest target the video encoder is built for. The stream header states a
/// level chosen for the peak, so the encoder is made with this peak and lowered
/// right away: raising the target later has room to go up to here.
const VIDEO_MAX_BPS: u32 = 100 * 1000 * 1000;
/// PyroWave target: 40 Mb/s, ten times what the video codec gets. PyroWave
/// spends bits instead of looking ahead: at 4 Mb/s a full-screen picture was
/// visibly poor, and 20 Mb/s still left it soft.
const PYROWAVE_BPS: u64 = 10 * 1000 * 1024 * 8;
const MIN_VIDEO_DMABUF_EXTENT: u32 = 128;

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

    /// Change the target bitrate from the next picture on.
    fn set_bitrate(&mut self, bits_per_second: u64) -> Result<(), Error> {
        let refused = |e| Error::RateControl {
            bits_per_second,
            source: Box::new(e),
        };
        match self {
            Self::Video(encoder) => {
                let bitrate = bits_per_second.min(u64::from(VIDEO_MAX_BPS)) as u32;
                encoder
                    .set_rate_control(RateControl::Cbr { bitrate })
                    .map_err(refused)
            }
            Self::Shaders(encoder) => {
                let bytes = (bits_per_second as f64 / 8.0 / f64::from(FRAMERATE)) as usize;
                encoder.set_max_frame_bytes(bytes).map_err(refused)
            }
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

    /// The upload image for pictures copied on the CPU, at the frame's own size.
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
    /// The target bitrate, in bits per second.
    bitrate: u64,
    /// The encoder for a capture the compositor wrote, its shaders converting.
    texture: Option<Engine>,
    /// The encoder for a picture copied on the CPU, and its upload image.
    planes: Option<(Engine, YuvUploader)>,
}

impl PFEncoder {
    /// Build the encoder for a stream of `width` x `height`.
    pub(crate) fn new(codec: CodecId, context: VideoContext, width: u32, height: u32) -> Self {
        let bitrate = if video_codec(codec).is_none() {
            PYROWAVE_BPS
        } else {
            u64::from(VIDEO_BPS)
        };
        Self {
            codec,
            context,
            width,
            height,
            bitrate,
            texture: None,
            planes: None,
        }
    }

    /// The range and matrix this codec's pictures are converted with.
    fn conversion(&self) -> (yuv::YuvRange, yuv::YuvStandardMatrix) {
        conversion(self.codec)
    }

    /// The encoder for the codec, at this stream's size.
    ///
    /// `from_texture` asks for the GPU colour conversion, which a capture read
    /// as a B,G,R,A texture needs and an uploaded NV12 picture does not.
    fn open(&self, from_texture: bool) -> Result<Engine, Error> {
        // The extent is the even one both codecs can code: an odd row or column has no chroma
        // in 4:2:0 and is dropped.
        let (width, height) = (even_extent(self.width), even_extent(self.height));
        let source = Source::Rgb(RgbSource::new(RgbFormat::BGRA, ColorSpec::Srgb));
        match video_codec(self.codec) {
            None => {
                let mut config = PyroWaveConfig::new(width, height, PyroWaveChroma::Yuv420)
                    .with_bit_rate(self.bitrate, f64::from(FRAMERATE));
                if from_texture {
                    config = config.with_source(source);
                }
                PyroWaveEncoder::new(self.context.clone(), config)
                    .map(Engine::Shaders)
                    .map_err(Error::boxed)
            }
            Some(codec) => {
                let mut config = EncodeConfig::new(codec, width, height)
                    .with_chroma_format(ChromaFormat::Yuv420)
                    .with_bit_depth(BitDepth::Eight)
                    .with_rate_control(RateControl::Cbr {
                        bitrate: VIDEO_MAX_BPS,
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
                    // RADV resets the GPU when AV1 uses CBR together with
                    // VK_VALVE_video_encode_rgb_conversion. Conversion::Encoder
                    // selects that hardware path automatically when the driver
                    // advertises support for it.
                    //
                    // Reproduction: 320x320 BGRA at 90 fps, CBR capped at
                    // 100,000,000 bit/s and lowered to 16,384,000 bit/s.
                    //
                    // This is not a DMA-BUF import or buffer-lifetime bug. The
                    // same reset happens when an ordinary image is copied into
                    // the encoder's own input image before encoding, and direct
                    // NV12 encoding with the same CBR settings works. The reset
                    // surfaces on the first submitted frame as ERROR_DEVICE_LOST
                    // from vkGetQueryPoolResults and vkWaitSemaphores.
                    //
                    // Copying an imported DMA-BUF does not avoid the problem:
                    // Access::Copy still reads the copied image through hardware
                    // RGB conversion. Full-range colour is not the trigger either;
                    // limited-range CBR fails in the same way.
                    //
                    // Convert the texture with the compute-shader converter
                    // instead. That avoids the broken hardware path while keeping
                    // CBR, full-range colour, and support for allocated and
                    // imported DMA-BUFs. Restrict the workaround to AV1 texture
                    // input: YUV uploads do not take this branch, and the other
                    // codecs do not need this change.
                    //
                    // This is independent of pixelforge's non-aligned visible-size
                    // fix. That fix is still required for correct decoded dimensions.
                    if codec == Codec::AV1 {
                        config = config.with_conversion(ConversionPreference::Shader);
                    }
                }
                let encoder = Encoder::new(self.context.clone(), config).map_err(Error::boxed)?;
                let mut engine = Engine::Video(encoder);
                engine.set_bitrate(self.bitrate)?;
                Ok(engine)
            }
        }
    }

    /// Whether this codec reads a dma-buf as planes rather than a texture.
    ///
    /// `None` is a format this encoder does not import at all.
    fn as_planes(&self, code: DrmFourcc) -> Option<bool> {
        as_planes(self.codec, code)
    }

    /// The encoder for one of the two ways, built on first use.
    fn engine(&mut self, planes: bool) -> Result<&mut Engine, Error> {
        let (width, height) = (self.width, self.height);
        if planes {
            if self.planes.is_none() {
                let engine = self.open(false)?;
                let uploader =
                    engine.uploader(&self.context, even_extent(width), even_extent(height))?;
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
            self.texture
                .as_mut()
                .ok_or_else(|| not_built(width, height))
        }
    }

    /// A stream describes pictures of one size; a resized window is a new one.
    fn resized(&mut self, width: u32, height: u32) {
        if (width, height) != (self.width, self.height) {
            let bitrate = self.bitrate;
            *self = Self::new(self.codec, self.context.clone(), width, height);
            self.bitrate = bitrate;
        }
    }

    /// Follow a new target bitrate on whichever engines exist already.
    fn set_engine_bitrate(&mut self, bits_per_second: u64) -> Result<(), Error> {
        if let Some(engine) = self.texture.as_mut() {
            engine.set_bitrate(bits_per_second)?;
        }
        if let Some((engine, _)) = self.planes.as_mut() {
            engine.set_bitrate(bits_per_second)?;
        }
        Ok(())
    }

    /// The encoder a copied picture goes into, and its upload image.
    ///
    /// Both halves are borrowed at once, which is why this is a method and not
    /// two calls: the picture borrows the image while the encoder reads it.
    fn planes_encoder(&mut self) -> Result<(&mut Engine, &mut YuvUploader), Error> {
        let (width, height) = (self.width, self.height);
        if self.planes.is_none() {
            let engine = self.open(false)?;
            let uploader =
                engine.uploader(&self.context, even_extent(width), even_extent(height))?;
            self.planes = Some((engine, uploader));
        }
        match self.planes.as_mut() {
            Some((engine, uploader)) => Ok((engine, uploader)),
            None => Err(not_built(width, height)),
        }
    }

    /// Encode a picture this side copied out of a capture.
    fn encode_pixels(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        force_keyframe: bool,
    ) -> Result<Vec<u8>, Error> {
        assert!(
            rgba.len() == width as usize * height as usize * 4,
            "a capture is {}x{} R,G,B,A, and this one is {} bytes",
            width,
            height,
            rgba.len()
        );
        self.resized(width, height);
        let (range, matrix) = self.conversion();
        let planes =
            nv12(rgba, width, height, range, matrix).map_err(encode_error(width, height))?;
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
    ///
    /// `dst_size` is the window the client declared the buffer covers. The stream is
    /// coded at that size when the allocation covers it, and at the allocation's size
    /// otherwise: pixelforge cannot import a buffer smaller than the encoder. A padded
    /// buffer is still a picture of the declared window, and the encoder's RGB source
    /// samples the whole texture into the extent it is built at.
    #[cfg(target_os = "linux")]
    fn encode_dmabuf(
        &mut self,
        dmabuf: &Dmabuf,
        dst_size: (u32, u32),
        force_keyframe: bool,
    ) -> Result<Vec<u8>, Error> {
        let allocation = dmabuf.size();
        let (width, height) = (
            dst_size.0.min(allocation.w as u32),
            dst_size.1.min(allocation.h as u32),
        );
        if width == 0 || height == 0 {
            return Err(unsupported(dmabuf, "a picture with no pixels"));
        }
        if video_codec(self.codec).is_some()
            && (width < MIN_VIDEO_DMABUF_EXTENT || height < MIN_VIDEO_DMABUF_EXTENT)
        {
            let pixels = wire::Pixels::try_from(wire::Frame::Dmabuf {
                dmabuf: dmabuf.clone(),
                dst_size: (width, height),
            })
            .map_err(encode_error(width, height))?;
            return self.encode_pixels(&pixels.pixels, pixels.width, pixels.height, force_keyframe);
        }
        let buffer = Imported::try_from(dmabuf)?;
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
            wire::Frame::Pixels(pixels) => {
                self.encode_pixels(&pixels.pixels, pixels.width, pixels.height, force_keyframe)
            }
            #[cfg(target_os = "linux")]
            wire::Frame::Dmabuf { dmabuf, dst_size } => {
                self.encode_dmabuf(dmabuf, *dst_size, force_keyframe)
            }
        }
    }

    fn set_bitrate(&mut self, bits_per_second: u64) -> Result<(), Error> {
        self.bitrate = bits_per_second;
        self.set_engine_bitrate(bits_per_second)
    }
}
