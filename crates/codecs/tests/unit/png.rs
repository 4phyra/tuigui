//! A capture's pixels, encoded.

use crate::Encoder as _;

/// A 2x2 picture: red, green, blue, white, in the B,G,R,A order a capture delivers.
const PIXELS: [u8; 16] = [
    0, 0, 255, 255, // red
    0, 255, 0, 255, // green
    255, 0, 0, 255, // blue
    255, 255, 255, 255, // white
];

const RGBA: [u8; 16] = [
    255, 0, 0, 255, // red
    0, 255, 0, 255, // green
    0, 0, 255, 255, // blue
    255, 255, 255, 255, // white
];

/// The PNG's pixels, for asserting an encoder put the right picture on the page.
fn decode(png: &[u8]) -> (Vec<u8>, u32, u32) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .expect("the encoded PNG has a header");
    let mut buffer = vec![
        0;
        reader
            .output_buffer_size()
            .expect("the PNG names its buffer size")
    ];
    let info = reader.next_frame(&mut buffer).expect("the PNG decodes");
    buffer.truncate(info.buffer_size());
    (buffer, info.width, info.height)
}

#[test]
fn pixels_encode_as_an_rgba_png() {
    let encoded = crate::png::Encoder
        .encode(
            &wire::Frame::Pixels(wire::Pixels {
                pixels: PIXELS.to_vec(),
                width: 2,
                height: 2,
            }),
            false,
        )
        .expect("a copied picture is encodable");
    assert_eq!(decode(&encoded), (RGBA.to_vec(), 2, 2));
}
