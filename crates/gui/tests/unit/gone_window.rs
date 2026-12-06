//! A window that opened and died before this side could serve it.
//!
//! The program opens a window, the servant goes to wire it, and by then the window's handle is
//! already dead. That is not a failure of the session: there is nothing to serve, and the
//! session's other windows carry on. The whole path is real here — `serve_window` itself, its
//! announcement, its channels — over a link that goes nowhere, because the answer is decided
//! before the link is used.

use super::*;
use crate::windowing::Compositable;
use wire::message::Message;
use wire::transport::{Connection, Transport};
use wire::CodecId;

/// A link with nothing at the other end.
#[derive(Clone)]
struct Wire {
    out: flume::Sender<Message>,
    incoming: flume::Receiver<Message>,
}

impl Wire {
    fn pair() -> (Self, Self) {
        let (client_out, server_in) = flume::unbounded();
        let (server_out, client_in) = flume::unbounded();
        (
            Self {
                out: client_out,
                incoming: client_in,
            },
            Self {
                out: server_out,
                incoming: server_in,
            },
        )
    }
}

#[async_trait::async_trait]
impl Transport for Wire {
    fn name(&self) -> &'static str {
        "gone-window"
    }

    async fn new() -> std::io::Result<Self> {
        Err(std::io::Error::other(
            "a test link is made with Wire::pair, not discovered",
        ))
    }

    fn address(&self) -> String {
        "gone-window".to_owned()
    }

    fn from_magic(_name: &str, _address: &str) -> Option<Self> {
        None
    }

    async fn connect(&self) -> std::io::Result<Connection> {
        Ok(Connection::new(self.clone()))
    }

    async fn accept(&self) -> std::io::Result<Connection> {
        Ok(Connection::new(self.clone()))
    }

    async fn send(&self, message: &Message) -> std::io::Result<()> {
        self.out
            .send_async(message.clone())
            .await
            .map_err(|_| std::io::Error::other("the other end is gone"))
    }

    async fn recv(&self) -> std::io::Result<Option<Message>> {
        Ok(self.incoming.recv_async().await.ok())
    }
}

/// A window whose handle is already dead: every question about it answers "there is nothing".
struct GoneWindow;

#[async_trait::async_trait]
impl Compositable for GoneWindow {
    fn key_input(&self, _event: termina::event::KeyEvent) {}

    fn pointer_input(&self, _event: termina::event::MouseEvent, _winsize: rustix::termios::Winsize) {}

    async fn capture(&self) -> Option<wire::Frame> {
        None
    }

    fn size_px(&self) -> Option<(u32, u32)> {
        None
    }

    fn set_size(&self, _size: (u32, u32)) {}

    fn is_popup(&self) -> bool {
        false
    }

    fn title(&self) -> Option<String> {
        None
    }

    async fn recv_new_child(&self) -> Option<Box<dyn Compositable>> {
        std::future::pending().await
    }

    async fn recv_new_popup(&self) -> Option<Box<dyn Compositable>> {
        std::future::pending().await
    }

    fn terminate(&self) {}

    async fn wait_exit(&self) {
        std::future::pending().await
    }
}

/// Serving a window that is already gone answers `Ok(None)`; it is not a session failure.
#[tokio::test]
async fn a_window_that_died_before_it_was_served_is_not_a_failure() {
    let (client_end, _server_end) = Wire::pair();
    let connection = Connection::new(client_end);
    let (_news, rebroadcaster) = tokio::sync::broadcast::channel(8);

    let served = serve_window(
        Box::new(GoneWindow),
        CodecId::Jpeg,
        crate::DebugOptions::default(),
        connection,
        rebroadcaster,
    )
    .await;

    assert!(
        matches!(served, Ok(None)),
        "a window that is already gone is nothing to serve, not a failure"
    );
}
