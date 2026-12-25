use super::*;

#[tokio::test]
async fn exit_asks_the_root_to_close_on_its_existing_channel() {
    let (input, _input) = flume::unbounded();
    let (close, closed) = flume::unbounded();
    publish_root(input, Arc::new(std::sync::RwLock::new(None)), 1.0, close);

    let answer = state().clone().call(Context::current(), Action::Exit).await;

    assert_eq!(answer, Ok(None));
    assert_eq!(closed.recv_async().await, Ok(()));
}

/// The program drew its picture at the session's scale, so a place in the picture is that many
/// pane pixels further out — a click aimed at the middle of a 1.25 session is not the middle.
#[test]
fn a_picture_pixel_is_scaled_into_the_pane() {
    assert_eq!(pane_pixels(100, 40, 1.0), (100, 40));
    assert_eq!(pane_pixels(100, 40, 1.25), (125, 50));
    assert_eq!(pane_pixels(800, 600, 2.0), (1600, 1200));
}

#[test]
fn a_percentage_is_a_place_in_the_picture_and_the_edges_are_its_last_pixels() {
    let picture = (800, 600);
    assert_eq!(place(Position { x: 0, y: 0 }, picture), (0, 0));
    assert_eq!(place(Position { x: 50, y: 50 }, picture), (400, 300));
    assert_eq!(place(Position { x: 100, y: 100 }, picture), (799, 599));
}

#[test]
fn a_rgba_capture_encodes_as_an_rgba_png() {
    // A 2x2 picture, red green blue white, in the order the session delivers it.
    let pixels = vec![
        255, 0, 0, 255, // red
        0, 255, 0, 255, // green
        0, 0, 255, 255, // blue
        255, 255, 255, 255, // white
    ];
    use codecs::Encoder as _;

    let frame = wire::Frame::Pixels(wire::Pixels {
        pixels,
        width: 2,
        height: 2,
    });
    let png = codecs::png::Encoder
        .encode(&frame, false)
        .expect("a 2x2 RGBA picture is encodable");
    let decoder = png::Decoder::new(std::io::Cursor::new(&png));
    let mut reader = decoder.read_info().expect("the encoded PNG has a header");
    let mut rgba = vec![
        0;
        reader
            .output_buffer_size()
            .expect("the PNG names its buffer size")
    ];
    let info = reader.next_frame(&mut rgba).expect("the PNG decodes");
    assert_eq!(
        &rgba[..info.buffer_size()],
        &[
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 255, 255, // white
        ]
    );
}
