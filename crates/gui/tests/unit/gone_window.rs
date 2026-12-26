//! A window that opened and died before this side could serve it.
//!
//! The program opens a window, the servant goes to wire it, and by then the window's handle is
//! already dead. That is not a failure of the session: there is nothing to serve, and the
//! session's other windows carry on. The whole path is real here — `serve_window` itself, its
//! announcement, its channels — over a link that goes nowhere, because the answer is decided
//! before the link is used.

use super::*;
use crate::windowing::Compositable;
use wire::message::{proto, Message};
use crate::multiplexed_connection::MultiplexedConnection;
use wire::transport::{Connection, Link, Transport};
use wire::CodecId;

/// A link with nothing at the other end.
#[derive(Clone)]
struct Wire {
    out: flume::Sender<proto::Packet>,
    incoming: flume::Receiver<proto::Packet>,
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
}

#[async_trait::async_trait]
impl Link for Wire {
    fn bandwidth_estimate(&self) -> u64 {
        wire::transport::FALLBACK_BANDWIDTH_BPS
    }

    async fn send(&self, packet: proto::Packet) -> std::io::Result<()> {
        self.out
            .send_async(packet)
            .await
            .map_err(|_| std::io::Error::other("the other end is gone"))
    }

    async fn recv(&self) -> std::io::Result<Option<Message>> {
        match self.incoming.recv_async().await {
            Ok(packet) => {
                let body = packet
                    .message
                    .ok_or_else(|| std::io::Error::other("a mock packet had no body"))?;
                Ok(Some(body))
            }
            Err(_) => Ok(None),
        }
    }
}

/// A window whose handle is already dead: every question about it answers "there is nothing".
struct GoneWindow;

#[async_trait::async_trait]
impl Compositable for GoneWindow {
    fn key_input(&self, _event: ui_events::keyboard::KeyboardEvent) {}

    fn pointer_input(
        &self,
        _event: termina::event::MouseEvent,
        _winsize: rustix::termios::Winsize,
    ) {
    }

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
        None,
        CodecId::Jpeg,
        1.0,
        crate::DebugOptions::default(),
        MultiplexedConnection::test_one(connection),
        rebroadcaster,
    )
    .await;

    assert!(
        matches!(served, Ok(None)),
        "a window that is already gone is nothing to serve, not a failure"
    );
}

/// A window that is there when it is served and gone when the servant first looks.
///
/// The size and the title were read while the window still existed; the picture it answers with
/// is the "there is nothing" of a window the session has let go.
struct DyingWindow;

#[async_trait::async_trait]
impl Compositable for DyingWindow {
    fn key_input(&self, _event: ui_events::keyboard::KeyboardEvent) {}

    fn pointer_input(
        &self,
        _event: termina::event::MouseEvent,
        _winsize: rustix::termios::Winsize,
    ) {
    }

    async fn capture(&self) -> Option<wire::Frame> {
        None
    }

    fn read_last_captured(&self) -> Option<wire::Frame> {
        None
    }

    fn size_px(&self) -> Option<(u32, u32)> {
        Some((96, 64))
    }

    fn set_size(&self, _size: (u32, u32)) {}

    fn is_popup(&self) -> bool {
        false
    }

    fn title(&self) -> Option<String> {
        Some("dying".to_owned())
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

/// A window that dies as the servant starts ends with `CloseWindow`, not with a failure.
///
/// The box it was placed in is read while the window is still there, so the servant that is
/// spawned afterwards has nothing left to fail on: its first capture is the window being over,
/// and the far side is told to forget the cells that were announced for it.
#[tokio::test]
async fn a_window_that_dies_as_it_is_served_ends_with_close_window() {
    let (client_end, server_end) = Wire::pair();
    let connection = Connection::new(client_end);
    let (news, rebroadcaster) = tokio::sync::broadcast::channel(8);

    // The announcement and its answer are one turn: `serve_window` does not come back until it
    // has been told the surface is registered, so the answer is given while it waits.
    let serve = serve_window(
        Box::new(DyingWindow),
        None,
        CodecId::Jpeg,
        1.0,
        crate::DebugOptions::default(),
        MultiplexedConnection::test_one(connection),
        rebroadcaster,
    );
    let answer = async {
        let surface = match server_end.recv().await {
            Ok(Some(Message::OpenWindow(proto::packet::OpenWindow {
                surface: Some(surface),
                ..
            }))) => surface,
            other => panic!("the first message is the window's announcement: {other:?}"),
        };
        news.send(Message::WindowCreated(proto::packet::WindowCreated {
            surface: Some(surface),
        }))
            .expect("the servant is waiting for this answer");
        surface
    };
    let (served, surface) = tokio::join!(serve, answer);
    let Ok(Some((_placed, servant))) = served else {
        panic!("a window that is there when served is served");
    };

    servant
        .await
        .expect("the servant ends with the window, not with a failure");

    let mut closed = false;
    while let Ok(Some(message)) = server_end.recv().await {
        if matches!(message, Message::CloseWindow(proto::packet::CloseWindow {
            surface: Some(closed_surface),
        }) if closed_surface == surface)
        {
            closed = true;
            break;
        }
    }
    assert!(closed, "the far side is told the window is over");
}

/// A window that stays up: nothing it answers ever ends the servant.
struct AliveWindow;

#[async_trait::async_trait]
impl Compositable for AliveWindow {
    fn key_input(&self, _event: ui_events::keyboard::KeyboardEvent) {}

    fn pointer_input(
        &self,
        _event: termina::event::MouseEvent,
        _winsize: rustix::termios::Winsize,
    ) {
    }

    async fn capture(&self) -> Option<wire::Frame> {
        std::future::pending().await
    }

    fn read_last_captured(&self) -> Option<wire::Frame> {
        None
    }

    fn size_px(&self) -> Option<(u32, u32)> {
        Some((96, 64))
    }

    fn set_size(&self, _size: (u32, u32)) {}

    fn is_popup(&self) -> bool {
        false
    }

    fn title(&self) -> Option<String> {
        Some("alive".to_owned())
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

/// The pane dropping its close request is this window being over, not the session failing.
///
/// Only the close sender is dropped: the window's size, input and child channels stay alive, so
/// the arm that ends the servant is the close one and no other. The far side is still told the
/// window is gone.
#[tokio::test]
async fn a_dropped_close_request_ends_the_window_not_the_session() {
    let (client_end, server_end) = Wire::pair();
    let connection = Connection::new(client_end);
    let (news, rebroadcaster) = tokio::sync::broadcast::channel(8);

    // As above: the announcement is answered while `serve_window` waits for it.
    let serve = serve_window(
        Box::new(AliveWindow),
        None,
        CodecId::Jpeg,
        1.0,
        crate::DebugOptions::default(),
        MultiplexedConnection::test_one(connection),
        rebroadcaster,
    );
    let answer = async {
        let surface = match server_end.recv().await {
            Ok(Some(Message::OpenWindow(proto::packet::OpenWindow {
                surface: Some(surface),
                ..
            }))) => surface,
            other => panic!("the first message is the window's announcement: {other:?}"),
        };
        news.send(Message::WindowCreated(proto::packet::WindowCreated {
            surface: Some(surface),
        }))
            .expect("the servant is waiting for this answer");
        surface
    };
    let (served, surface) = tokio::join!(serve, answer);
    let Ok(Some((placed, servant))) = served else {
        panic!("a window that is there when served is served");
    };

    // The close ask goes, the rest of the placement stays: a dropped sender is all this side
    // hears of a window whose placement was let go.
    let window = placed;
    drop(window.close);
    // Held so the other arms are not the ones that fire.
    let _kept = (
        window.set_size,
        window.size,
        window.title,
        window.input,
        window.new_children,
        window.new_popups,
        window.rank,
        window.render,
    );

    servant
        .await
        .expect("the window is over; the session is not");

    let mut closed = false;
    while let Ok(Some(message)) = server_end.recv().await {
        if matches!(message, Message::CloseWindow(proto::packet::CloseWindow {
            surface: Some(closed_surface),
        }) if closed_surface == surface)
        {
            closed = true;
            break;
        }
    }
    assert!(closed, "the far side is told the window is over");
}
