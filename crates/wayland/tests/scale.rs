//! The session's numbers, as each kind of client sees them.
//!
//! One case per way a real client can answer a scale: what it was configured with, what
//! buffer it committed, and what the session captured. The client is `wayland-probe`,
//! which prints every fact it used, so the test never has to ask the session.

use std::time::{Duration, Instant};

use wayland::{Options, WaylandServer};

/// How long each wait is allowed before it is reported as the thing that did not happen.
const DEADLINE: Duration = Duration::from_secs(20);

/// A session at `dpi`, with the probe running in `mode`, answering with the frame it
/// captured, the size the session reports its window at, and every line the client printed.
fn probe(mode: &str, dpi: f64, dmabuf: bool) -> (wire::Frame, (u32, u32), Vec<String>) {
    let mut server = WaylandServer::new(Options {
        resolution: (320, 200),
        default_window_size: (160, 100),
        dpi,
        refresh_hz: 60,
        use_x11: false,
        key_releases_reported: false,
    })
    .expect("a Wayland session");

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_wayland-probe"));
    command.env("TUIGUI_PROBE", mode);
    if dmabuf {
        command.env("TUIGUI_PROBE_DMABUF", "1");
    }
    let words = server.spawn(command).expect("spawn the probe client");

    let (spoken, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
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
        assert!(
            Instant::now() < admitted,
            "the client committed a window and none was admitted within {DEADLINE:?}"
        );
    };

    // The capture waits on the client's commit, which the server only delivers while
    // it is stepped: the future runs on a runtime thread, the stepping on this one.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let (taken, frame) = std::sync::mpsc::channel();
    let capturing = window.clone();
    runtime.spawn(async move {
        let _ = taken.send(capturing.capture().await);
    });

    let captured_at = Instant::now() + DEADLINE;
    let captured = loop {
        match frame.recv_timeout(Duration::from_millis(2)) {
            Ok(captured) => break captured,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                server.step(Duration::from_millis(2));
                assert!(
                    Instant::now() < captured_at,
                    "a committed picture was not captured within {DEADLINE:?}"
                );
            }
            Err(e) => panic!("the capture did not answer: {e}"),
        }
    };
    let Some(frame) = captured else {
        let said: Vec<String> = heard.try_iter().collect();
        panic!("the session captured no frame; client said {said:?}");
    };
    // The window's own size: what the session reports it is, as opposed to what the picture
    // carries -- a dmabuf's allocation has a size of its own.
    let window_size = window.size();
    let lines: Vec<String> = heard.try_iter().collect();
    // The mode every case shares: the logical size multiplied by the scale, which is the
    // number a session that had stopped being logical would get wrong while still configuring
    // its client with something sane.
    let side = |units: u32| (f64::from(units) * dpi).round() as u32;
    assert_said(
        &lines,
        &format!("PROBE mode {}x{}@60000", side(320), side(200)),
    );
    (frame, window_size, lines)
}

/// The client said `line`, or the test says everything it did say.
fn assert_said(said: &[String], line: &str) {
    assert!(
        said.iter().any(|said| said == line),
        "the client never said {line:?}; it said {said:?}"
    );
}

/// The four quadrant colours are where the client drew them.
fn quadrants(frame: &wire::Frame) {
    let wire::Frame::Pixels(wire::Pixels {
        pixels,
        width,
        height,
    }) = frame
    else {
        panic!("the probe commits shared memory, so the capture is pixels");
    };
    let at = |col: u32, row: u32| {
        let o = (row * width + col) as usize * 4;
        &pixels[o..o + 4]
    };
    // B, G, R, A, which is what the client wrote and what the capture carries.
    let expect = [
        ((0, 0), [0x00, 0x00, 0xff, 0xff]),
        ((width - 1, 0), [0x00, 0xff, 0x00, 0xff]),
        ((0, height - 1), [0xff, 0x00, 0x00, 0xff]),
        ((width - 1, height - 1), [0x00, 0xff, 0xff, 0xff]),
    ];
    for ((col, row), colour) in expect {
        assert_eq!(
            at(col, row),
            colour,
            "the pixel at ({col}, {row}) of a {}x{} picture is not the quadrant the client drew",
            width,
            height
        );
    }
}

#[test]
fn a_client_that_ignores_the_scale_draws_the_configure() {
    let (frame, window, lines) = probe("plain", 1.25, false);
    assert_said(&lines, "PROBE configure 320x200");
    assert_said(&lines, "PROBE scale 1");
    assert_said(&lines, "PROBE buffer 320x200");
    assert_eq!(frame.size(), (320, 200), "the picture is what it drew");
    assert_eq!(window, (320, 200), "so is the window");
    quadrants(&frame);
}

#[test]
fn a_client_with_only_the_integer_scale_draws_at_the_floor() {
    // `--scale 1.25` advertises 1 as the integer, so a client that rounds down
    // commits the configure itself rather than 1.6 times it.
    let (frame, window, lines) = probe("integer", 1.25, false);
    assert_said(&lines, "PROBE scale 1");
    assert_said(&lines, "PROBE buffer 320x200");
    assert_eq!(frame.size(), (320, 200), "the picture is what it drew");
    assert_eq!(
        window,
        (320, 200),
        "and the window is the buffer it committed"
    );
    quadrants(&frame);
}

#[test]
fn a_client_that_rounds_the_scale_up_draws_bigger_than_the_pane() {
    let (frame, window, lines) = probe("double", 1.25, false);
    assert_said(&lines, "PROBE scale 2");
    assert_said(&lines, "PROBE buffer 640x400");
    assert_eq!(
        frame.size(),
        (640, 400),
        "a client that draws twice its logical size commits a buffer twice the configure"
    );
    assert_eq!(window, (640, 400), "and the window follows the buffer");
    quadrants(&frame);
}

#[test]
fn a_client_with_fractional_scale_and_a_viewport_draws_the_pane() {
    let (frame, window, lines) = probe("fractional", 1.25, false);
    assert_said(&lines, "PROBE configure 320x200");
    assert_said(&lines, "PROBE scale 1.25");
    assert_said(&lines, "PROBE buffer 400x250");
    assert_said(&lines, "PROBE destination 320x200");
    assert_eq!(
        frame.size(),
        (400, 250),
        "1.25 of the configure is the buffer this client commits"
    );
    assert_eq!(
        window,
        (400, 250),
        "the window is the destination in the pane's pixels, which is the buffer here"
    );
    quadrants(&frame);
}

#[test]
fn a_client_with_fractional_scale_and_no_viewport_still_draws_1_25() {
    let (frame, window, lines) = probe("fractional-bare", 1.25, false);
    assert_said(&lines, "PROBE scale 1.25");
    assert_said(&lines, "PROBE buffer 400x250");
    assert_eq!(
        frame.size(),
        (400, 250),
        "without a viewport the buffer is the picture, at 1.25 of the configure"
    );
    assert_eq!(window, (400, 250), "and the window is that picture");
    quadrants(&frame);
}

/// A shared-memory picture is copied 1:1, so its allocation is what the session holds: there
/// is no resample on that path, and honouring a viewport destination would need one. The
/// dmabuf case below is the one the session can honour.
#[ignore = "a shared-memory picture has no resample: the allocation is the picture"]
#[test]
fn a_padded_buffer_is_displayed_at_its_destination() {
    // The client declares 320x200 through the viewport and allocates 659 pixels wide for it.
    // What the pane shows is the window the client declared, not its allocation: a picture
    // wider than the box it is placed in is fitted by its own aspect, which shrinks it.
    let (frame, window, lines) = probe("padded", 1.25, false);
    assert_said(&lines, "PROBE buffer 659x250");
    assert_said(&lines, "PROBE destination 320x200");
    assert_eq!(
        window,
        (400, 250),
        "the window is the destination, in the pane's pixels"
    );
    assert_eq!(
        frame.size(),
        (400, 250),
        "the picture is the destination, not the 659-pixel allocation"
    );
}

#[test]
fn a_padded_dmabuf_is_displayed_at_its_destination() {
    // A dmabuf is imported rather than read, and the client padded it: 659 pixels for a
    // 320x200 window. The whole buffer maps onto the destination, so the picture the pane
    // shows is the destination -- a picture at the allocation's width is fitted by its own
    // aspect and comes out shorter than the box.
    let (frame, window, lines) = probe("padded", 1.25, true);
    assert_said(&lines, "PROBE buffer 659x250");
    assert_said(&lines, "PROBE destination 320x200");
    assert_eq!(
        window,
        (400, 250),
        "the window is the destination, in the pane's pixels"
    );
    assert_eq!(
        frame.size(),
        (400, 250),
        "the picture is the destination, not the 659-pixel allocation"
    );
}
