//! Stock desktop programs draw into the headless session.
//!
//! One generated case per entry below: the program is spawned in a private
//! session, its first window is captured, and the picture must carry more
//! than one colour — a flat picture is a window that painted nothing.
#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use codecs::CodecExt as _;
use wayland::{Options, WaylandServer};
use wire::Pixels;

/// How long each wait is allowed before it is reported as the thing that did not happen.
const DEADLINE: Duration = Duration::from_secs(10);

macro_rules! compat {
    ($($case:ident => ($program:literal, $args:expr)),* $(,)?) => {
        $(
            #[test]
            fn $case() {
                run(stringify!($case), $program, $args);
            }
        )*
    };
}

// The fixed list of programs the session is checked against. `apps.nix` next
// to this file puts the same packages in the `wayland-compat-test` shell.
compat! {
    weston_flower => ("weston-flower", &[]),
    weston_smoke => ("weston-smoke", &[]),
    weston_presentation_shm => ("weston-presentation-shm", &[]),
    weston_terminal => ("weston-terminal", &[]),
    weston_subsurfaces => ("weston-subsurfaces", &[]),
    weston_scaler => ("weston-scaler", &[]),
    weston_fullscreen => ("weston-fullscreen", &[]),
    weston_stacking => ("weston-stacking", &[]),
    weston_resizor => ("weston-resizor", &[]),
    weston_clickdot => ("weston-clickdot", &[]),
    weston_editor => ("weston-editor", &[]),
    weston_constraints => ("weston-constraints", &[]),
    weston_multi_resource => ("weston-multi-resource", &[]),
    foot => ("foot", &["sh", "-c", "echo tuigui-compat; sleep 60"]),
    kitty => (
        "kitty",
        &["--config", "NONE", "sh", "-c", "echo tuigui-compat; sleep 60"]
    ),
    xeyes => ("xeyes", &[]),
    glxgears => ("glxgears", &[]),
}

fn run(name: &str, program: &str, args: &[&str]) {
    run_inner(name, program, args, false);
}

fn run_inner(name: &str, program: &str, args: &[&str], encode: bool) {
    let mut server = WaylandServer::new(Options {
        resolution: (320, 200),
        default_window_size: (320, 200),
        dpi: 1.0,
        refresh_hz: 60,
        key_releases_reported: false,
    })
    .expect("a Wayland session");

    let mut command = Command::new(program);
    command.args(args);
    let words = server
        .spawn(command)
        .unwrap_or_else(|e| panic!("could not spawn {program}: {e}"));

    let (spoken, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(words).lines() {
            let Ok(line) = line else { break };
            if spoken.send(line).is_err() {
                break;
            }
        }
    });

    let admitted = Instant::now() + DEADLINE;
    let window = loop {
        server.step(Duration::from_millis(2));
        if let Some(window) = server.root_tree() {
            break window;
        }
        let said: Vec<String> = heard.try_iter().collect();
        assert!(
            server.is_running(),
            "{program} exited before committing a window; it said {said:?}"
        );
        assert!(
            Instant::now() < admitted,
            "{program} committed no window within {DEADLINE:?}; it said {said:?}"
        );
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");

    let captured_at = Instant::now() + DEADLINE;
    let mut blank: Option<Pixels> = None;
    loop {
        let (taken, taken_rx) = std::sync::mpsc::channel();
        let capturing = window.clone();
        runtime.spawn(async move {
            let _ = taken.send(capturing.capture().await);
        });
        let frame = loop {
            match taken_rx.recv_timeout(Duration::from_millis(2)) {
                Ok(frame) => break frame,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    server.step(Duration::from_millis(2));
                    if Instant::now() >= captured_at {
                        let said: Vec<String> = heard.try_iter().collect();
                        fail(
                            name,
                            program,
                            &said,
                            blank.as_ref(),
                            format!("no varied picture within {DEADLINE:?}"),
                        );
                    }
                }
                Err(e) => panic!("{program}: the capture did not answer: {e}"),
            }
        };
        let Some(frame) = frame else {
            let said: Vec<String> = heard.try_iter().collect();
            panic!("{program}: the session captured no frame; it said {said:?}");
        };
        if encode {
            assert!(
                matches!(&frame, wire::Frame::Dmabuf { .. }),
                "expected a dmabuf"
            );
            let size = frame.size();
            let mut encoder = codecs::CodecId::H264
                .to_encoder(size)
                .expect("a hardware H.264 encoder");
            let stream = encoder
                .encode(&frame, false)
                .unwrap_or_else(|e| panic!("encoding a {size:?} frame failed: {e}"));
            assert!(!stream.is_empty(), "the first frame carries its picture");
            let mut decoder = codecs::CodecId::H264
                .to_decoder()
                .expect("a hardware H.264 decoder");
            let picture = decoder
                .decode(&stream)
                .expect("decodes")
                .expect("a picture");
            assert_eq!((picture.width, picture.height), size);
        }
        let pixels = Pixels::try_from(frame.clone()).unwrap_or_else(|e| {
            let said: Vec<String> = heard.try_iter().collect();
            panic!("{program}: the captured frame could not be read: {e}; it said {said:?}");
        });
        if variation(&pixels).is_some_and(|spread| spread > 1.0) {
            break;
        }
        // A flat picture: wait for the next commit, which an animating or
        // still-loading program draws on its own.
        blank = Some(pixels);
    }
}

#[test]
fn xeyes_stream() {
    run_inner("xeyes_stream", "xeyes", &[], true);
}

/// How much the picture varies: the largest per-channel standard deviation
/// over its colour channels (alpha excluded). Zero is one flat colour, which is
/// what a window that painted nothing looks like.
fn variation(pixels: &Pixels) -> Option<f64> {
    use fovea::analyze::statistics::{image_statistics, ChannelStatistics};
    use fovea::image::Image;
    use fovea::pixel::Bgra8;

    // wire's pixels are B,G,R,A, which is fovea's Bgra8 layout.
    let image = Image::<Bgra8>::from_bytes_copy(
        pixels.width as usize,
        pixels.height as usize,
        &pixels.pixels,
    )
    .ok()?;
    let stats: [ChannelStatistics<std::num::Saturating<u8>>; 4] = image_statistics(&image);
    stats[..3]
        .iter()
        .filter_map(ChannelStatistics::std_dev)
        .reduce(f64::max)
}

/// Report a failure with the client's own words and the last captured picture
/// saved as a PNG (the capture may have been a dmabuf, which only becomes
/// pixels through `Pixels::try_from`).
fn fail(name: &str, program: &str, said: &[String], pixels: Option<&Pixels>, why: String) -> ! {
    let saved = pixels.map(|pixels| save_png(name, pixels));
    let where_to_look = match &saved {
        Some(Ok(path)) => format!("the last capture is at {}", path.display()),
        Some(Err(e)) => format!("the last capture could not be saved as png: {e}"),
        None => "no picture was captured".to_owned(),
    };
    panic!("{program}: {why}; it said {said:?}; {where_to_look}");
}

/// wire's pixels are B,G,R,A; PNG and image want R,G,B,A.
fn rgba(pixels: &Pixels) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(pixels.pixels.len());
    for px in pixels.pixels.chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    rgba
}

fn save_png(name: &str, pixels: &Pixels) -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join("tuigui-wayland-compat");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.png"));
    write_png(&path, pixels)?;
    Ok(path)
}

fn write_png(path: &Path, pixels: &Pixels) -> std::io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        pixels.width,
        pixels.height,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgba(pixels))?;
    Ok(())
}


