//! The AV1 pair on this machine's video engine.
//!
//! The tests skip when no device can do it, which is the by-design failure:
//! there is no software AV1 to fall back to.

use codecs::{CodecExt as _, CodecId};

/// The codec these tests run.
const CODEC: CodecId = CodecId::Av1;
/// What both halves draw: small, even, and the same in every test.
const SIZE: (u32, u32) = (128, 128);

/// Whether this machine has an AV1 video engine, printing why not when it has
/// none.
fn backend() -> bool {
    match (CODEC.to_encoder(SIZE), CODEC.to_decoder()) {
        (Ok(_), Ok(_)) => true,
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipping: {e}");
            false
        }
    }
}

/// A solid red picture comes back red: lossy 4:2:0, so the assertion is the
/// colour and not the bytes.
#[test]
fn a_picture_round_trips() {
    if !backend() {
        return;
    }
    let mut encoder = CODEC.to_encoder(SIZE).expect("an encoder");
    let rgba = [255u8, 0, 0, 255].repeat(128 * 128);
    let frame = wire::Frame::Pixels(wire::Pixels {
        pixels: rgba,
        width: 128,
        height: 128,
    });
    let stream = encoder.encode(&frame, false).expect("encode");
    assert!(!stream.is_empty(), "the first frame carries its picture");

    let mut decoder = CODEC.to_decoder().expect("a decoder");
    let picture = decoder
        .decode(&stream)
        .expect("decodes")
        .expect("a picture");
    assert_eq!((picture.width, picture.height), (128, 128));
    let pixel = &picture.rgb[..3];
    assert!(
        pixel[0] > 150 && pixel[1] < 110 && pixel[2] < 110,
        "red stayed red: {pixel:?}"
    );
}
