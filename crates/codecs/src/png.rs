//! PNG, as one still picture per frame.
//!
//! No stream and no state: one capture in, one picture out, which is what makes it the
//! codec for a caller that asks for a frame rather than for a stream.
//!
//! Both arms of a capture are taken here — pixels this side already copied, and the
//! client's linear dmabuf mapped the way the JPEG path maps it — so a caller does not have
//! to know which form its window's client draws in.

use crate::Error;

/// The PNG encoder: stateless, because a PNG is a whole picture.
#[derive(Debug, Default)]
pub struct Encoder;

impl crate::Encoder for Encoder {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn encode(&mut self, frame: &wire::Frame, _force_keyframe: bool) -> Result<Vec<u8>, Error> {
        let wire::Pixels {
            pixels: mut rgba,
            width,
            height,
        } = wire::Pixels::try_from(frame.clone())
            .map_err(|e| Error::UnsupportedDmabuf(e.to_string()))?;
        // A picture arrives B,G,R,A, and a PNG's rows are R,G,B,A.
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|source| Error::Encode {
                width,
                height,
                source: Box::new(source),
            })?;
            writer
                .write_image_data(&rgba)
                .map_err(|source| Error::Encode {
                    width,
                    height,
                    source: Box::new(source),
                })?;
        }
        Ok(png)
    }
}

#[cfg(test)]
#[path = "../tests/unit/png.rs"]
mod tests;
