//! A second `tui` dialing the same gui after the first one goes away reconnects it.
//!
//! The client binds one unix socket for its whole life. A first peer dials, registers the
//! window and receives frames; the connection is dropped (the tui process exiting), and a
//! second peer dials the same address. The gui's accept loop must install the new link and
//! its servant must re-announce the window and stream frames again.

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use termlens::Terminal;
use wire::message::{proto, Message, SurfaceId};
use wire::transport::{Connection, Transport};

const SIZE: (u16, u16) = (80, 24);
const WAIT: Duration = Duration::from_secs(20);

fn runtime_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tuigui-reconnect-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a runtime dir to bind under");
    dir
}

fn runnable(runtime: &Path, command: &str) -> PathBuf {
    let path = runtime.join("run");
    std::fs::write(&path, command).expect("a runnable script");
    let mut permissions = std::fs::metadata(&path)
        .expect("the script that was just written")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).expect("the script is executable");
    path
}

fn require_foot() {
    let ok = std::process::Command::new("foot")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    assert!(ok, "foot is not runnable here; run this test inside `nix develop`");
}

async fn dial(path: &Path) -> Connection {
    let address = path.to_str().expect("a utf-8 socket path");
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let socket = wire::unix::UnixSocket::from_magic("unix", address)
            .expect("the unix transport reads its own announcement");
        match tokio::time::timeout(WAIT, socket.connect()).await {
            Ok(Ok(connection)) => return connection,
            Ok(Err(e)) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the gui never accepted a connection at {}: {e}",
                    path.display()
                );
            }
            Err(_) => panic!(
                "the gui accepted the socket but never answered the greeting at {}",
                path.display()
            ),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn next(connection: &Connection) -> Message {
    tokio::time::timeout(WAIT, connection.recv())
        .await
        .expect("a message arrives before the deadline")
        .expect("the link stays readable")
        .expect("the peer does not close")
}

/// Dials `address` and answers the window announcement.
async fn dial_and_register(address: &Path) -> (Connection, SurfaceId) {
    let connection = dial(address).await;
    let surface = loop {
        match next(&connection).await {
            Message::OpenWindow(proto::packet::OpenWindow {
                surface: Some(surface),
                ..
            }) => break surface,
            Message::Error(proto::packet::Error { message: said }) => {
                panic!("the gui reported an error: {said}")
            }
            _ => {}
        }
    };
    connection
        .send(Message::WindowCreated(proto::packet::WindowCreated {
            surface: Some(surface),
        }))
        .await
        .expect("the announcement is answered");
    (connection, surface)
}

/// Waits for the window's frame, failing explicitly if the deadline passes.
async fn wait_for_frame(connection: &Connection, surface: SurfaceId) {
    let got_frame = |message: Message, surface: SurfaceId| {
        matches!(
            message,
            Message::Frame(proto::packet::Frame {
                surface: Some(got),
                bytes: Some(_),
                ..
            }) if got == surface
        )
    };
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let message = match tokio::time::timeout_at(deadline, connection.recv()).await {
            Ok(Ok(Some(message))) => message,
            other => panic!(
                "awaited a frame for {surface:?} within {WAIT:?}, got {other:?}"
            ),
        };
        if got_frame(message.clone(), surface) {
            break;
        }
        if let Message::Error(proto::packet::Error { message: said }) = message {
            panic!("the gui reported an error: {said}");
        }
    }
}

/// Dials `address`, answers the window announcement, and waits for that window's frame.
async fn reconnect_and_stream(address: &Path) {
    let (connection, surface) = dial_and_register(address).await;
    wait_for_frame(&connection, surface).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopening_the_server_reconnects_the_client() {
    require_foot();
    let runtime = runtime_dir("streaming");
    let program = runnable(
        &runtime,
        "#!/bin/sh\nexec foot -- sh -c 'while true; do echo tick; sleep 0.1; done'\n",
    );

    let _session = Terminal::builder()
        .size(SIZE.0, SIZE.1)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(60))
        .args(["--channel", "unix", "--codec", "jpeg"])
        .arg(&program)
        .spawn(env!("CARGO_BIN_EXE_gui"))
        .expect("the gui starts in its pty");

    let address = runtime.join("tuigui.sock");
    reconnect_and_stream(&address).await;
    // Dropping the first connection is the first `tui` exiting.
    reconnect_and_stream(&address).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_static_program_reaches_a_reopened_tui() {
    require_foot();
    let runtime = runtime_dir("static");
    let program = runnable(
        &runtime,
        "#!/bin/sh\nexec foot -o cursor.blink=no -- sh -c 'echo tick; sleep 60'\n",
    );

    let _session = Terminal::builder()
        .size(SIZE.0, SIZE.1)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(60))
        .args(["--channel", "unix", "--codec", "jpeg"])
        .arg(&program)
        .spawn(env!("CARGO_BIN_EXE_gui"))
        .expect("the gui starts in its pty");

    let address = runtime.join("tuigui.sock");
    let (first, surface) = dial_and_register(&address).await;
    wait_for_frame(&first, surface).await;
    // Let any startup commits drain until the window has been quiet for a while: the premise
    // is that the program inside sends no new frame once settled.
    let quiet = Duration::from_millis(500);
    let settled = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match tokio::time::timeout_at(settled, tokio::time::timeout(quiet, first.recv())).await {
            Ok(Err(_)) => break,
            Ok(Ok(_)) => {}
            Err(_) => panic!("the program never stopped drawing within 5s"),
        }
    }
    // Dropping the first connection is the first `tui` exiting; the program inside has drawn
    // once and commits nothing more.
    drop(first);
    let (second, surface) = dial_and_register(&address).await;
    wait_for_frame(&second, surface).await;
}
