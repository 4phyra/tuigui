//! One stream's decoder, and the last picture as the answer to a stretch that
//! produced nothing new.

use pixelforge::pyrowave::PyroWaveDecodeConfig;
use pixelforge::{
    BitDepth, ChromaFormat, Codec, DecodeConfig, DecodeStatus, DecodedFrame, Decoder, FramePoll,
    VideoContext, YuvDownloader,
};
use yuv::{yuv_nv12_to_rgb, YuvBiPlanarImage, YuvConversionMode, YuvRange, YuvStandardMatrix};

use super::shared::hardware_unavailable;
use crate::{CodecId, Error, Frame};

/// One stream's decoder, for whichever codec the session announced.
pub(crate) struct PFDecoder {
    inner: Decoder,
    downloader: YuvDownloader,
    last: Option<Frame>,
    pts: u64,
    range: YuvRange,
    matrix: YuvStandardMatrix,
}

impl PFDecoder {
    /// Build the decoder; the stream says what size its pictures are.
    pub(crate) fn new(codec: CodecId, context: VideoContext) -> Result<Self, Error> {
        let (inner, range, matrix) = match codec {
            CodecId::PyroWave => (
                Decoder::new_pyrowave(context.clone(), PyroWaveDecodeConfig::default())
                    .map_err(Error::boxed)?,
                YuvRange::Limited,
                YuvStandardMatrix::Bt709,
            ),
            _ => {
                let codec = match codec {
                    CodecId::Av1 => Codec::AV1,
                    _ => Codec::H264,
                };
                (
                    Decoder::new(context.clone(), DecodeConfig::new(codec))
                        .map_err(|e| hardware_unavailable("decoder", "Vulkan Video", e))?,
                    YuvRange::Full,
                    YuvStandardMatrix::Bt601,
                )
            }
        };
        let downloader = YuvDownloader::new(&context).map_err(Error::boxed)?;
        Ok(Self {
            inner,
            downloader,
            last: None,
            pts: 0,
            range,
            matrix,
        })
    }

    /// One decoded picture, as R,G,B at the size the stream carries.
    fn pixels(&mut self, surface: &DecodedFrame, len: usize) -> Result<Frame, Error> {
        let downloaded = self.downloader.download(surface).map_err(|e| Error::Decode {
            len,
            source: Box::new(e),
        })?;
        let (width, height) = (downloaded.width, downloaded.height);
        if (downloaded.chroma_format, downloaded.bit_depth) != (ChromaFormat::Yuv420, BitDepth::Eight)
        {
            return Err(Error::Decode {
                len,
                source: Box::new(std::io::Error::other(
                    "only 8-bit 4:2:0 pictures are read back",
                )),
            });
        }
        let image = YuvBiPlanarImage {
            y_plane: &downloaded.y,
            y_stride: width,
            uv_stride: width.div_ceil(2) * 2,
            uv_plane: &downloaded.uv,
            width,
            height,
        };
        let mut rgb = vec![0u8; width as usize * height as usize * 3];
        yuv_nv12_to_rgb(
            &image,
            &mut rgb,
            width * 3,
            self.range,
            self.matrix,
            YuvConversionMode::Balanced,
        )
        .map_err(|e| Error::Decode {
            len,
            source: Box::new(e),
        })?;
        Ok(Frame { width, height, rgb })
    }
}

impl crate::Decoder for PFDecoder {
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "codec.decode", skip_all)
    )]
    fn decode(&mut self, stream: &[u8]) -> Result<Option<Frame>, Error> {
        let mut decoded = false;
        if !stream.is_empty() {
            // A buffer that carries no complete coded frame, or one that
            // cannot be decoded without a keyframe, is not an error.
            decoded = self
                .inner
                .decode(stream, self.pts)
                .map_err(Error::boxed)?
                == DecodeStatus::Decoded;
            self.pts += 1;
        }
        let mut picture = None;
        while let FramePoll::Frame(frame) = self.inner.try_next_frame().map_err(Error::boxed)? {
            picture = Some(self.pixels(&frame, stream.len())?);
        }
        // The decode is asynchronous: this call's frame may still be on the
        // GPU, and waiting is what makes the answer "this packet's picture".
        if decoded && picture.is_none() {
            if let Some(frame) = pollster::block_on(self.inner.next_frame()).map_err(Error::boxed)? {
                picture = Some(self.pixels(&frame, stream.len())?);
            }
        }
        match picture {
            Some(picture) => {
                self.last = Some(picture.clone());
                Ok(Some(picture))
            }
            None => Ok(self.last.clone()),
        }
    }
}

