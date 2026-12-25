//! The AV1 pair on this machine's video engine.
//!
//! The tests skip when no device can do it, which is the by-design failure:
//! there is no software AV1 to fall back to.

use codecs::{CodecExt as _, CodecId};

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
