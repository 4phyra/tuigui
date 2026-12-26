//! The GPU acceptance test for the dmabuf path: a real EGL client's frames must
//! reach the AV1 encoder as a dmabuf, and come back as a picture that is not
//! uniformly black.
//!
//! Off unless `TUIGUI_GPU_TESTS=1`: it needs a GPU with a working VAAPI driver
//! and `es2gears_wayland` from the dev shell, which renders through EGL and
//! commits what EGL allocates: a linux-dmabuf buffer.
//!
//! What it proves, in one run: the client advertised a dmabuf, the session
//! described it, the encoder imported it as a VAAPI surface, `scale_vaapi`
//! converted it to NV12, and `av1_vaapi` made a stream the decoder turned back
//! into pixels. Any step failing is the error this test prints, with the driver's
//! own words.

use std::time::{Duration, Instant};

use codecs::CodecExt as _;
use wayland::{Options, WaylandServer};

/// How long the whole acceptance may take before it is a failure.
const DEADLINE: Duration = Duration::from_secs(60);
/// How many non-black pictures count as "the client is drawing through the GPU".
const FRAMES: usize = 3;

#[test]
fn a_gl_client_reaches_the_encoder_as_a_dmabuf() {
    if std::env::var_os("TUIGUI_GPU_TESTS").is_none() {
        eprintln!("skipping: TUIGUI_GPU_TESTS is not set");
        return;
    }
    let mut server = WaylandServer::new(Options {
        resolution: (640, 480),
        default_window_size: (640, 480),
        dpi: 1.0,
        refresh_hz: 60,
        key_releases_reported: false,
        fullscreen: true,
    })
    .expect("a Wayland session");
    ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Debug);

    let words = server
        .spawn(std::process::Command::new(on_path("es2gears_wayland")))
        .expect("spawn es2gears_wayland");
    // Drained continuously: a full pipe stalls the client, and its words are the
    // diagnosis when a step fails.
    let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let said_by_client = said.clone();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(words).lines() {
            let Ok(line) = line else { break };
            said_by_client.lock().expect("the words").push(line);
        }
    });

    let deadline = Instant::now() + DEADLINE;
    let window = loop {
        server.step(Duration::from_millis(2));
        if let Some(window) = server.root_tree() {
            break window;
        }
        assert!(
            Instant::now() < deadline,
            "es2gears_wayland committed a window and none was admitted within {DEADLINE:?}; \
             it said {:?}",
            said.lock().expect("the words")
        );
    };

    // The capture waits on the client's commits, which only arrive while the
    // session is stepped: the future runs on a runtime thread, the stepping on
    // this one.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let mut encoder: Option<Box<dyn codecs::Encoder>> = None;
    let mut decoder: Option<Box<dyn codecs::Decoder>> = None;
    // The size the decoder's stream is at, so a resized window rebuilds it.
    let mut decoded_size: Option<(u32, u32)> = None;
    let mut pictures = 0;

    while pictures < FRAMES {
        let (taken, captured) = std::sync::mpsc::channel();
        let window_for_capture = window.clone();
        runtime.spawn(async move {
            let _ = taken.send(window_for_capture.capture().await);
        });
        let captured = loop {
            match captured.recv_timeout(Duration::from_millis(2)) {
                Ok(captured) => break captured,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    server.step(Duration::from_millis(2));
                    assert!(
                        Instant::now() < deadline,
                        "{pictures} of {FRAMES} pictures arrived within {DEADLINE:?}; \
                         es2gears_wayland said {:?}",
                        said.lock().expect("the words")
                    );
                }
                Err(e) => panic!("the capture did not answer: {e}"),
            }
        };
        let Some(frame) = captured else {
            panic!("the session let the window go before {FRAMES} pictures");
        };
        if !matches!(frame, wire::Frame::Dmabuf { .. }) {
            panic!(
                "the client committed pixels through wl_shm, so the dmabuf branch was not \
                 taken; es2gears_wayland said {:?}",
                said.lock().expect("the words")
            );
        }
        let size = frame.size();
        let encoder = match &mut encoder {
            Some(encoder) => encoder,
            None => encoder.insert(
                codecs::CodecId::H264
                    .to_encoder(size)
                    .expect("a hardware H.264 encoder"),
            ),
        };
        let stream = match encoder.encode(&frame, false) {
            Ok(stream) => stream,
            Err(e) => panic!(
                "encoding a {}x{} dmabuf failed: {e}; es2gears_wayland said {:?}",
                size.0,
                size.1,
                said.lock().expect("the words")
            ),
        };
        // The frame holds the client's buffer; the encode is over, so it goes back.
        drop(frame);
        if stream.is_empty() {
            // The codec held the frame back; the picture comes with a later one.
            continue;
        }
        // A resized window is a new stream: the encoder is rebuilt for the new
        // size, and its first frame carries a fresh sequence header and an IDR.
        // A decoder that followed the old stream is the half that cannot follow
        // this one, which is exactly the case the codec contract says to rebuild
        // from the keyframe.
        if decoded_size != Some(size) {
            decoder = Some(
                codecs::CodecId::H264
                    .to_decoder()
                    .expect("a hardware H.264 decoder"),
            );
            decoded_size = Some(size);
        }
        let decoder = match &mut decoder {
            Some(decoder) => decoder,
            None => panic!("the decoder was not built for {size:?}"),
        };
        let picture = match decoder.decode(&stream) {
            Ok(Some(picture)) => picture,
            Ok(None) => continue,
            Err(e) => {
                let head = &stream[..stream.len().min(16)];
                panic!(
                    "decoding the encoder's own {}-byte stream failed: {e}; head {head:02x?}",
                    stream.len()
                );
            }
        };
        let lit = picture
            .rgb
            .chunks_exact(3)
            .filter(|p| *p != [0, 0, 0])
            .count();
        if lit == 0 {
            panic!(
                "a decoded frame of {}x{} is uniformly black, so the dmabuf import produced \
                 no picture; es2gears_wayland said {:?}",
                picture.width,
                picture.height,
                said.lock().expect("the words")
            );
        }
        pictures += 1;
    }
}

/// A program from `PATH`, which is where the dev shell puts the test client.
fn on_path(name: &str) -> std::path::PathBuf {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{name} is not on PATH; run this from the dev shell"))
}
