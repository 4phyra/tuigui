//! The PyroWave pair on this machine's compute shaders.
//!
//! The tests skip when no device can run the shaders, which is the by-design
//! failure: there is no software PyroWave.

use codecs::{CodecExt as _, CodecId};

/// The codec these tests run.
const CODEC: CodecId = CodecId::PyroWave;
/// What both halves draw: small, even, and the same in every test.
const SIZE: (u32, u32) = (128, 128);

/// Whether this machine can run the shaders, printing why not when it cannot.
fn backend() -> bool {
    match (CODEC.to_encoder(SIZE), CODEC.to_decoder()) {
        (Ok(_), Ok(_)) => true,
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipping: {e}");
            false
        }
    }
}

/// One frame in, one picture out.
#[test]
fn a_picture_round_trips() {
    if !backend() {
        return;
    }
    let mut encoder = CODEC.to_encoder(SIZE).expect("an encoder");
    let bgra = [0u8, 0, 255, 255].repeat(128 * 128);
    let frame = wire::Frame::Pixels(wire::Pixels {
        pixels: bgra,
        width: 128,
        height: 128,
    });
    let stream = encoder.encode(&frame, false).expect("encode");
    assert!(!stream.is_empty(), "every frame is a whole picture");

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

/// A quieter stream is answered with the last picture.
#[test]
fn the_last_frame_is_the_answer_to_a_quiet_stream() {
    if !backend() {
        return;
    }
    let mut encoder = CODEC.to_encoder(SIZE).expect("an encoder");
    let bgra = [0u8, 0, 255, 255].repeat(128 * 128);
    let frame = wire::Frame::Pixels(wire::Pixels {
        pixels: bgra,
        width: 128,
        height: 128,
    });
    let stream = encoder.encode(&frame, false).expect("encode");
    let mut decoder = CODEC.to_decoder().expect("a decoder");
    let first = decoder
        .decode(&stream)
        .expect("decodes")
        .expect("a picture");
    let again = decoder.decode(&stream).expect("decodes");
    assert_eq!(
        again.as_ref().map(|f| f.rgb.as_slice()),
        Some(first.rgb.as_slice())
    );
}

/// One picture needs no history: each frame stands alone.
#[test]
fn a_frame_needs_no_history() {
    if !backend() {
        return;
    }
    let mut encoder = CODEC.to_encoder(SIZE).expect("an encoder");
    let mut decoder = CODEC.to_decoder().expect("a decoder");
    let frame = |shade: u8| {
        wire::Frame::Pixels(wire::Pixels {
            pixels: [shade, 0, 255 - shade, 255].repeat(128 * 128),
            width: 128,
            height: 128,
        })
    };
    let _ = encoder.encode(&frame(0x20), false).expect("encode");
    let second = encoder.encode(&frame(0x80), false).expect("encode");
    assert!(
        decoder.decode(&second).expect("decodes").is_some(),
        "a picture decodes without the one before it"
    );
}
