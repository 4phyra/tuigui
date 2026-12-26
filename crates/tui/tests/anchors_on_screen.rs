//! Anchor cells already on the screen are rescanned when their window opens.
//!
//! A fresh `tui` reading a pane that already carries the client's screen sees the anchor cells
//! before the window is registered on the wire. They are forwarded unblanked and the scan has no
//! surface to look for, so the position is only found if registering the window makes the proxy
//! scan the grid it already holds.

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use termlens::{Graphics, Terminal};
use wire::message::{proto, FramePosition, Message, SurfaceId, ANCHOR_BG};
use wire::transport::Transport as _;
use wire::unix::UnixSocket;

const SIZE: (u16, u16) = (80, 24);
const WAIT: Duration = Duration::from_secs(10);

/// The signature the client's window cells carry.
const SURFACE: SurfaceId = SurfaceId::new('█', (1, 2, 3), ANCHOR_BG);

fn runtime_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tuigui-tui-anchors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a runtime dir to bind under");
    dir
}

/// A program that writes `screen` once and then stays open with no further output.
fn script(runtime: &Path, screen: &[u8]) -> PathBuf {
    let screen_path = runtime.join("screen.bin");
    std::fs::write(&screen_path, screen).expect("the screen bytes");
    let path = runtime.join("run");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncat '{}'\nexec sleep 60\n",
            screen_path.display()
        ),
    )
    .expect("a runnable script");
    let mut permissions = std::fs::metadata(&path)
        .expect("the script that was just written")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).expect("the script is executable");
    path
}

/// The surface's cells, drawn at row 2 column 3 (zero-based), and nothing else.
fn anchor_cells() -> Vec<u8> {
    let mut bytes = b"\x1b[2;3H".to_vec();
    bytes.extend_from_slice(
        format!(
            "\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}m",
            SURFACE.fg().0, SURFACE.fg().1, SURFACE.fg().2, SURFACE.bg().0, SURFACE.bg().1, SURFACE.bg().2
        )
        .as_bytes(),
    );
    for _ in 0..4 {
        bytes.extend_from_slice(SURFACE.symbol().to_string().as_bytes());
    }
    bytes.extend_from_slice(b"\x1b[0m");
    bytes
}

/// The announcement of `socket`, drawn as a barcode on row 6.
fn barcode(socket: &UnixSocket) -> Vec<u8> {
    let magic = socket.to_magic();
    let mut bytes = b"\x1b[6;1H".to_vec();
    cellcode::encode(&magic, |cell| {
        bytes.extend_from_slice(
            format!(
                "\x1b[38;2;{};{};{}m",
                cell.fg.0, cell.fg.1, cell.fg.2
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(cell.symbol.to_string().as_bytes());
    })
    .expect("the announcement fits in cells");
    bytes.extend_from_slice(b"\x1b[0m");
    bytes
}

/// One frame of a flat colour, encoded by the codec the session decodes with.
fn codec_frame(width: u32, height: u32) -> Vec<u8> {
    let mut encoder = codecs::jpeg::Encoder::new().expect("an encoder");
    let bgra = vec![20u8, 20, 20, 255].repeat((width * height) as usize);
    let frame = wire::Frame::Pixels(wire::Pixels {
        pixels: bgra,
        width,
        height,
    });
    codecs::Encoder::encode(&mut encoder, &frame, false).expect("encode a frame")
}

/// The client's half of the session: greet the dialing tui, open the window, send one frame,
/// and keep the link alive until the test has seen the picture on the terminal.
async fn serve(socket: UnixSocket, done: tokio::sync::oneshot::Receiver<()>) {
    let connection = socket.accept().await.expect("the tui dials the announcement");
    connection
        .send(Message::OpenWindow(proto::packet::OpenWindow {
            surface: Some(SURFACE),
            codec: codecs::CodecId::Jpeg as i32,
        }))
        .await
        .expect("the window announcement goes out");
    loop {
        match connection.recv().await.expect("the link stays readable") {
            Some(Message::WindowCreated(proto::packet::WindowCreated {
                surface: Some(surface),
            })) if surface == SURFACE => break,
            Some(Message::WindowCreated(_)) => {}
            other => panic!("awaited WindowCreated for {SURFACE:?}, got {other:?}"),
        }
    }
    connection
        .send(Message::Frame(proto::packet::Frame {
            surface: Some(SURFACE),
            seq: 0,
            position: Some(FramePosition {
                z: 0,
                cols: 8,
                rows: 4,
            }),
            bytes: Some(codec_frame(64, 48)),
        }))
        .await
        .expect("the frame goes out");
    let _ = done.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anchors_already_on_the_screen_are_scanned_when_the_window_opens() {
    let runtime = runtime_dir();
    let socket = UnixSocket::at(runtime.join("fake-client.sock"))
        .await
        .expect("the client's socket binds");
    let mut screen = anchor_cells();
    screen.extend_from_slice(&barcode(&socket));
    let program = script(&runtime, &screen);

    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve(socket, done_rx));

    let mut session = Terminal::builder()
        .size(SIZE.0, SIZE.1)
        .graphics(Graphics::Kitty)
        .cell_size(8, 16)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(30))
        .arg(&program)
        .spawn(env!("CARGO_BIN_EXE_tui"))
        .expect("the tui starts in its pty");

    let placed = session.wait_until_for(|screen| screen.graphics().total() > 0, WAIT);
    assert!(
        placed.is_ok(),
        "awaited a picture placement within {WAIT:?} while the window's anchor cells were already \
         on the screen; screen:\n{}",
        session.screen().full_text()
    );
    let _ = done_tx.send(());
    drop(session);
    server.await.expect("the client task does not panic");
}
