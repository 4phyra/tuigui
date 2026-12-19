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
use wire::message::{Message, SurfaceId};
use wire::transport::{Connection, Transport};

const SIZE: (u16, u16) = (80, 24);
const WAIT: Duration = Duration::from_secs(20);

fn runtime_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tuigui-reconnect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a runtime dir to bind under");
    dir
}

fn runnable(runtime: &Path) -> PathBuf {
    let path = runtime.join("run");
    std::fs::write(
        &path,
        "#!/bin/sh\nexec foot -- sh -c 'while true; do echo tick; sleep 0.1; done'\n",
    )
    .expect("a runnable script");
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

/// Dials `address`, answers the window announcement, and waits for that window's frame.
async fn reconnect_and_stream(address: &Path) {
    let connection = dial(address).await;
    let surface = loop {
        match next(&connection).await {
            Message::OpenWindow { surface, .. } => break surface,
            Message::Error(said) => panic!("the gui reported an error: {said}"),
            _ => {}
        }
    };
    connection
        .send(&Message::WindowCreated { surface })
        .await
        .expect("the announcement is answered");
    let got_frame = |message: Message, surface: SurfaceId| {
        matches!(
            message,
            Message::Frame {
                surface: got,
                bytes: Some(_),
                ..
            } if got == surface
        )
    };
    loop {
        let message = next(&connection).await;
        if got_frame(message.clone(), surface) {
            break;
        }
        if let Message::Error(said) = message {
            panic!("the gui reported an error: {said}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopening_the_server_reconnects_the_client() {
    require_foot();
    let runtime = runtime_dir();
    let program = runnable(&runtime);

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
