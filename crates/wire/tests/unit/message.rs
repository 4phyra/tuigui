use prost::Message as _;

use super::*;

/// Every variant survives a round trip, body and all.
#[test]
fn messages_round_trip() {
    for message in [
        Message::Ping(proto::packet::Ping {
            label: "unix-socket : 3f9a1c2b".into(),
        }),
        // An empty label is not the same as no label: the variant must still
        // survive, or a client would read it as a frame.
        Message::Ping(proto::packet::Ping {
            label: String::new(),
        }),
        Message::Pong(proto::packet::Pong {}),
        Message::Frame(proto::packet::Frame {
            surface: Some(SurfaceId::new('❋', (1, 2, 3), (4, 5, 6))),
            seq: 0,
            position: Some(FramePosition {
                z: 0,
                cols: 80,
                rows: 24,
            }),
            bytes: Some(b"raw frame bytes".to_vec()),
        }),
        // Not text, so a codec that assumed UTF-8 would show up here.
        Message::Frame(proto::packet::Frame {
            surface: Some(SurfaceId::new('\u{10eeee}', (0, 0, 0), (255, 255, 255))),
            seq: 1,
            position: Some(FramePosition {
                z: 9,
                cols: 1,
                rows: 1,
            }),
            bytes: Some(vec![0x00, 0xff, 0x1b, 0x9b]),
        }),
        // No pixels at all: a frame that only moves the picture already on the far side.
        Message::Frame(proto::packet::Frame {
            surface: Some(SurfaceId::new('▒', (7, 8, 9), (10, 11, 12))),
            seq: 2,
            position: Some(FramePosition {
                z: 1,
                cols: 12,
                rows: 5,
            }),
            bytes: None,
        }),
        Message::OpenWindow(proto::packet::OpenWindow {
            surface: Some(SurfaceId::new('❋', (9, 8, 7), (6, 5, 4))),
            codec: CodecId::H264 as i32,
        }),
        Message::CloseWindow(proto::packet::CloseWindow {
            surface: Some(SurfaceId::new('✳', (1, 1, 1), (2, 2, 2))),
        }),
        Message::WindowCreated(proto::packet::WindowCreated {
            surface: Some(SurfaceId::new('▙', (3, 2, 1), (6, 5, 4))),
        }),
        Message::Pace(proto::packet::Pace {
            surface: Some(SurfaceId::new('▙', (3, 2, 1), (6, 5, 4))),
            micros: 16_700,
        }),
        Message::CompositorRequest(proto::packet::CompositorRequest {}),
        Message::Error(proto::packet::Error {
            message: "the peer refused the frame".into(),
        }),
        Message::Error(proto::packet::Error {
            message: String::new(),
        }),
    ] {
        // The body is not itself wire-shaped: it is carried inside a `Packet`, which is what the
        // codec writes and reads.
        let bytes = proto::Packet::from(message.clone()).encode_to_vec();
        let back = proto::Packet::decode(&bytes[..])
            .expect("protobuf messages decode")
            .message
            .expect("a packet carries a body");
        assert_eq!(back, message, "round trip lost something");
    }
}

/// The variants are distinguishable, which is the whole point of the message kind.
#[test]
fn variants_do_not_collide() {
    let ping = proto::Packet::from(Message::Ping(proto::packet::Ping {
        label: String::new(),
    }))
    .encode_to_vec();
    let pong = proto::Packet::from(Message::Pong(proto::packet::Pong {}))
        .encode_to_vec();
    assert_ne!(ping, pong);
}

/// A truncated or garbage message is an error, not a guess.
#[test]
fn malformed_messages_are_rejected() {
    // Empty input is a well-formed protobuf packet with no body in it: a body is what the
    // session needs, so an empty body is refused as much as an empty packet is.
    let empty = proto::Packet::decode(&[][..]).expect("empty input is well-formed protobuf");
    assert!(empty.message.is_none(), "empty input is not a message");

    assert!(
        proto::Packet::decode(&[0xff, 0x01][..]).is_err(),
        "bytes that are not a protobuf message must be refused, not guessed at"
    );
    // A real message cut in half: the protobuf body is complete-shaped, so a
    // truncated body is caught by decoding rather than by chance.
    let mut full = proto::Packet::from(Message::Ping(proto::packet::Ping {
        label: "a label".into(),
    }))
    .encode_to_vec();
    full.truncate(full.len() / 2);
    assert!(
        proto::Packet::decode(&full[..]).is_err(),
        "half a message must not decode"
    );
}
