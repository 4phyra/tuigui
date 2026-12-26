//! The AV1 pair on this machine's video engine.
//!
//! The tests skip when no device can do it, which is the by-design failure:
//! there is no software AV1 to fall back to.

use codecs::{CodecExt as _, CodecId};

#[cfg(target_os = "linux")]
use pixelforge::{
    Codec, ColorRange, ColorSpec, Conversion, ConversionPreference, EncodeConfig,
    Encoder as PixEncoder, RateControl, RgbFormat, RgbSource, Source, StreamColor,
    VideoContextBuilder,
};
#[cfg(target_os = "linux")]
use smithay::backend::allocator::{
    dmabuf::{Dmabuf, DmabufFlags},
    Fourcc, Modifier,
};
#[cfg(target_os = "linux")]
use std::os::fd::AsFd;

/// The codec these tests run.
const CODEC: CodecId = CodecId::Av1;
/// What both halves draw: small, even, and the same in every test.
const SIZE: (u32, u32) = (128, 128);
/// A size the codec's coded extent pads: AV1 aligns to 64x16, so this catches
/// readback code that assumes tightly packed planes.
const NON_ALIGNED_SIZE: (u32, u32) = (130, 130);

/// Whether this machine has an AV1 video engine for `size`, printing why not when it has
/// none.
fn backend(size: (u32, u32)) -> bool {
    match (CODEC.to_encoder(size), CODEC.to_decoder()) {
        (Ok(_), Ok(_)) => true,
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipping: {e}");
            false
        }
    }
}

/// A solid red picture comes back red: lossy 4:2:0, so the assertion is the
/// colour and not the bytes.
fn round_trip(size: (u32, u32)) {
    if !backend(size) {
        return;
    }
    let mut encoder = CODEC.to_encoder(size).expect("an encoder");
    let rgba = [255u8, 0, 0, 255].repeat((size.0 * size.1) as usize);
    let frame = wire::Frame::Pixels(wire::Pixels {
        pixels: rgba,
        width: size.0,
        height: size.1,
    });
    let stream = encoder.encode(&frame, false).expect("encode");
    assert!(!stream.is_empty(), "the first frame carries its picture");

    let mut decoder = CODEC.to_decoder().expect("a decoder");
    let picture = decoder
        .decode(&stream)
        .expect("decodes")
        .expect("a picture");
    assert_eq!((picture.width, picture.height), size);
    let pixel = &picture.rgb[..3];
    assert!(
        pixel[0] > 150 && pixel[1] < 110 && pixel[2] < 110,
        "red stayed red: {pixel:?}"
    );
}

#[test]
fn a_picture_round_trips() {
    round_trip(SIZE);
}

#[test]
fn a_non_aligned_picture_round_trips() {
    round_trip(NON_ALIGNED_SIZE);
}

/// A BGRA DMA-BUF must survive AV1's CBR texture-encode path. The buffer's
/// contents are not inspected: this covers submission and decode, not colour.
#[cfg(target_os = "linux")]
#[test]
fn a_dmabuf_texture_frame_round_trips() {
    let size = (320, 320);
    if !backend(size) {
        return;
    }

    let context = match VideoContextBuilder::new()
        .require_encode(Codec::AV1)
        .build()
    {
        Ok(context) => context,
        Err(error) => {
            eprintln!("skipping: no AV1 DMA-BUF context: {error}");
            return;
        }
    };
    let config = EncodeConfig::av1(size.0, size.1)
        .with_chroma_format(pixelforge::ChromaFormat::Yuv420)
        .with_bit_depth(pixelforge::BitDepth::Eight)
        .with_rate_control(RateControl::Cbr {
            bitrate: 100 * 1000 * 1000,
        })
        .with_frame_rate(90, 1)
        .with_gop_size(30)
        .with_b_frames(0)
        .with_color(StreamColor::Sdr {
            range: ColorRange::Full,
        })
        .with_source(Source::Rgb(RgbSource::new(
            RgbFormat::BGRA,
            ColorSpec::Srgb,
        )));
    let mut hardware = match PixEncoder::new(context.clone(), config.clone()) {
        Ok(encoder) => encoder,
        Err(error) => {
            eprintln!("skipping: no hardware RGB conversion: {error}");
            return;
        }
    };
    if hardware.conversion() != Conversion::Encoder {
        eprintln!("skipping: this device has no vulnerable hardware RGB path");
        return;
    }
    hardware
        .set_rate_control(RateControl::Cbr {
            bitrate: 2 * 1000 * 1024 * 8,
        })
        .expect("the production target bitrate");
    let mut shader = match PixEncoder::new(
        context,
        config.with_conversion(ConversionPreference::Shader),
    ) {
        Ok(encoder) => encoder,
        Err(error) => {
            eprintln!("skipping: no shader conversion: {error}");
            return;
        }
    };
    shader
        .set_rate_control(RateControl::Cbr {
            bitrate: 2 * 1000 * 1024 * 8,
        })
        .expect("the production target bitrate");

    let hardware_formats = match hardware.dmabuf_format() {
        Ok(formats) => formats,
        Err(error) => {
            eprintln!("skipping: no hardware DMA-BUF formats: {error}");
            return;
        }
    };
    let shader_formats = match shader.dmabuf_format() {
        Ok(formats) => formats,
        Err(error) => {
            eprintln!("skipping: no shader DMA-BUF formats: {error}");
            return;
        }
    };
    let modifier = hardware_formats.modifiers.iter().find_map(|hardware| {
        let shader = shader_formats
            .modifiers
            .iter()
            .find(|shader| shader.modifier == hardware.modifier)?;
        (hardware.zero_copy
            && hardware.importable
            && hardware.exportable
            && shader.zero_copy
            && shader.importable
            && shader.exportable)
            .then_some(hardware.modifier)
    });
    let Some(modifier) = modifier else {
        eprintln!("skipping: no modifier both conversion paths can use");
        return;
    };
    let allocation = match hardware.allocate_input(&[modifier]) {
        Ok(allocation) => allocation,
        Err(error) => {
            eprintln!("skipping: cannot allocate the test DMA-BUF: {error}");
            return;
        }
    };
    assert!(
        allocation.is_zero_copy(),
        "the test needs a direct-read buffer"
    );
    assert_eq!(allocation.modifier(), modifier);
    let exported = match allocation.export() {
        Ok(exported) => exported,
        Err(error) => {
            eprintln!("skipping: cannot export the test DMA-BUF: {error}");
            return;
        }
    };
    assert_eq!(exported.format, Fourcc::Argb8888 as u32);

    let mut builder = Dmabuf::builder(
        (exported.width as i32, exported.height as i32),
        Fourcc::Argb8888,
        Modifier::from(exported.modifier),
        DmabufFlags::empty(),
    );
    for (index, plane) in exported.planes.iter().enumerate() {
        let fd = rustix::io::dup(exported.fd.as_fd()).expect("duplicate the DMA-BUF fd");
        let added = builder.add_plane(
            fd,
            index as u32,
            plane.offset.try_into().expect("a 32-bit plane offset"),
            plane.stride.try_into().expect("a 32-bit plane stride"),
        );
        assert!(added, "the DMA-BUF plane was added");
    }
    let dmabuf = builder.build().expect("the exported DMA-BUF has a plane");
    let frame = wire::Frame::Dmabuf {
        dmabuf,
        dst_size: size,
    };

    let mut encoder = CODEC.to_encoder(size).expect("an AV1 texture encoder");
    let stream = encoder
        .encode(&frame, false)
        .expect("AV1 CBR encoding of a BGRA DMA-BUF must not lose the device");
    assert!(!stream.is_empty(), "the first frame carries its picture");
    let mut decoder = CODEC.to_decoder().expect("an AV1 decoder");
    let picture = decoder
        .decode(&stream)
        .expect("the encoded DMA-BUF frame decodes")
        .expect("the first frame produces a picture");
    assert_eq!((picture.width, picture.height), size);
}
