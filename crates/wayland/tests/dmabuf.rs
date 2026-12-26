//! A client's dmabuf reaches the capture without a copy, and the commit gives the
//! buffer straight back so the program can draw again.
//!
//! No GPU is needed: the client commits a memfd dmabuf, so this is the protocol
//! round trip — import, commit, release, draw again. The GPU import belongs to the
//! encoder's own test, not here.

use std::time::{Duration, Instant};

use wayland::{Options, WaylandServer};

/// How long each wait is allowed before it is reported as the thing that did
/// not happen.
const DEADLINE: Duration = Duration::from_secs(20);

#[test]
fn a_dmabuf_commit_gives_the_buffer_back_at_once() {
    // The smoke client commits a dmabuf instead of an shm buffer. The variable
    // is inherited by the child the session spawns, and it is this test binary's
    // own environment that carries it.
    std::env::set_var("TUIGUI_PROBE_DMABUF", "1");

    let mut server = WaylandServer::new(Options {
        resolution: (320, 240),
        default_window_size: (320, 240),
        dpi: 1.0,
        refresh_hz: 60,
        key_releases_reported: false,
        fullscreen: true,
    })
    .expect("a Wayland session");

    let words = server
        .spawn(std::process::Command::new(env!(
            "CARGO_BIN_EXE_wayland-probe"
        )))
        .expect("spawn the smoke client");

    // The client's words, drained as they arrive: a full pipe would stall it,
    // and the release report is what the last assertion reads.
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

    // The capture is async and waits on the client's commit, which the server
    // only delivers while it is stepped: the future runs on a runtime thread and
    // the stepping happens on this one.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let (taken, frame) = std::sync::mpsc::channel();
    runtime.spawn(async move {
        let _ = taken.send(window.capture().await);
    });

    let captured_at = Instant::now() + DEADLINE;
    let captured = loop {
        match frame.recv_timeout(Duration::from_millis(2)) {
            Ok(captured) => break captured,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                server.step(Duration::from_millis(2));
                assert!(
                    Instant::now() < captured_at,
                    "a committed dmabuf was not captured within {DEADLINE:?}"
                );
            }
            Err(e) => panic!("the capture did not answer: {e}"),
        }
    };
    let Some(frame) = captured else {
        let said: Vec<String> = heard.try_iter().collect();
        panic!("the session captured no frame; client said {said:?}");
    };
    assert!(
        matches!(frame, wire::Frame::Dmabuf { .. }),
        "the session captured pixels instead of the client's dmabuf"
    );
    assert_eq!(
        frame.size(),
        (320, 240),
        "the picture carries the size the client drew at"
    );

    // The buffer was released when the picture was read, so the client has already been
    // told it may draw again — this frame holds nothing.
    let released_at = Instant::now() + DEADLINE;
    let mut said: Vec<String> = heard.try_iter().collect();
    loop {
        server.step(Duration::from_millis(2));
        said.extend(heard.try_iter());
        if said.iter().any(|line| line == "PROBE released") {
            break;
        }
        assert!(
            Instant::now() < released_at,
            "the client was not given its buffer back within {DEADLINE:?} of the picture \
             being read; client said {said:?}"
        );
    }
}
