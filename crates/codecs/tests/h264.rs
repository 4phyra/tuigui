//! The H.264 pair on this machine's video engine.
//!
//! The tests skip when no device can do it, which is the by-design failure:
//! there is no software H.264 to fall back to.

use codecs::{CodecExt as _, CodecId};

/// The codec these tests run.
const CODEC: CodecId = CodecId::H264;
/// What both halves draw: small, even, and the same in every test.
const SIZE: (u32, u32) = (128, 128);

/// Whether this machine has an H.264 video engine, printing why not when it
/// has none.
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

/// A quieter stream is answered with the last picture: a repaint gets what
/// the pane already shows, not nothing.
#[test]
fn the_last_frame_is_the_answer_to_a_quiet_stream() {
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

/// A forced keyframe decodes without the frames before it.
#[test]
fn a_forced_keyframe_starts_a_decode() {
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
    let keyframe = encoder.encode(&frame(0x80), true).expect("encode");
    assert!(
        decoder.decode(&keyframe).expect("decodes").is_some(),
        "a forced keyframe decodes on its own"
    );
}
