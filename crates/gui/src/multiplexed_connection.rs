//! The listener and the one active link behind it.
//!
//! The transport stays bound and announced for the whole session. A peer that reattaches dials
//! the same address; this side accepts every dial and swaps it in as the active link, dropping
//! the old one. Callers take [`MultiplexedConnection::conn`] when they need a link and await
//! [`MultiplexedConnection::reset`] to learn that a newer one has arrived.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use wire::message::Message;
use wire::transport::{Connection, Transport};

/// Pause after a failed accept so a transport that keeps failing cannot spin the runtime.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// A bound transport that accepts repeatedly, with one active link at a time.
#[derive(Clone, Debug)]
pub struct MultiplexedConnection {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    active: Mutex<Option<Connection>>,
    changed: watch::Sender<()>,
}

impl MultiplexedConnection {
    /// Wrap the first accepted `connection` and keep accepting on `transport` in its own task.
    ///
    /// The accept future is not a `select!` arm in the session loop: dropping a P2P accept
    /// mid-handshake would drop the peer. Here it runs to completion for every dial.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new(first: Connection, transport: Box<dyn Transport>) -> Self {
        let (changed, _) = watch::channel(());
        let inner = Arc::new(Inner {
            active: Mutex::new(Some(first)),
            changed,
        });
        let task_inner = inner.clone();
        tokio::spawn(async move {
            loop {
                match transport.accept().await {
                    Ok(connection) => {
                        *task_inner
                            .active
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(connection);
                        task_inner.changed.send_replace(());
                    }
                    Err(e) => {
                        log::warn!("could not accept a connection: {e}");
                        tokio::time::sleep(ACCEPT_RETRY).await;
                    }
                }
            }
        });
        Self { inner }
    }

    /// A manager with `connection` already active, for unit tests with no listener.
    #[cfg(all(test, feature = "test-windowing"))]
    pub fn test_one(connection: Connection) -> Self {
        let (changed, _) = watch::channel(());
        Self {
            inner: Arc::new(Inner {
                active: Mutex::new(Some(connection)),
                changed,
            }),
        }
    }

    fn current(&self) -> Option<Connection> {
        self.inner
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The active link's estimated capacity in bits per second.
    pub fn bandwidth_estimate(&self) -> u64 {
        match self.current() {
            Some(conn) => conn.bandwidth_estimate(),
            None => wire::transport::FALLBACK_BANDWIDTH_BPS,
        }
    }

    /// A receiver that fires whenever a new link is installed.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn reset(&self) -> watch::Receiver<()> {
        self.inner.changed.subscribe()
    }

    /// Send one message on the active link; a dead link drops the message.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn send(&self, message: &Message) -> std::io::Result<()> {
        loop {
            if let Some(conn) = self.current() {
                let _ = conn.send(message).await;
                return Ok(());
            }
            if self.reset().changed().await.is_err() {
                return Err(std::io::Error::other("the connection manager is closed"));
            }
        }
    }

    /// Read the next message from whichever link is active, following resets.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn recv(&self) -> std::io::Result<Option<Message>> {
        loop {
            let mut reset = self.reset();
            if let Some(conn) = self.current() {
                tokio::select! {
                    msg = conn.recv() => if let Ok(Some(msg)) = msg { return Ok(Some(msg)); },
                    _ = reset.changed() => continue,
                }
            }
            if reset.changed().await.is_err() {
                return Ok(None);
            }
        }
    }
}

