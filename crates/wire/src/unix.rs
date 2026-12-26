//! The unix socket transport: one path, both sides of a session.
//!
//! ```text
//!   one side: bind(path) ──▶ writes "unix : path" into its output ──▶ the other reads it
//!   the other: from_magic("unix", path) ──▶ connect()
//! ```
//!
//! The side that binds chooses the path, because nothing else can: a peer cannot write into
//! its filesystem, and a path provisioned from outside is a path two clients would share. It
//! picks under `XDG_RUNTIME_DIR` — private to the user, cleared on logout — and says so in
//! the output the other half is already reading.
//!
//! # Both halves are here
//!
//! [`UnixSocket`] dials *and* accepts. Either side of a session may take either role, and the
//! two roles are less different than they look: both end in a greeting and an answer, and
//! only the order differs — the one that dialed greets, and the one that was dialed answers.
//! A type that could only do one of them would be a type the other side cannot use, and the
//! server and the client are the same program's two ends rather than two kinds of thing.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::ReadHalf;
use tokio::sync::Mutex;
use tokio_util::codec::{FramedRead, FramedWrite};

use crate::message::{proto, Message};
use crate::transport::{framed_read, framed_write, Connection, Link, MessageCodec, Transport};

/// Stable key for this transport, as it appears in an announcement.
pub const NAME: &str = "unix";

/// A unix socket at a known path.
///
/// Cloneable, and the clone is the same listener: the accept loop holds one handle while another
/// announces the address, and each accepted stream gets its own link.
#[derive(Clone)]
pub struct UnixSocket {
    path: PathBuf,
    /// The bound listener, once bound.
    ///
    /// `None` until [`UnixSocket::bind`], and kept afterwards so a second call is not a
    /// rebind. An `Arc` because a listener is shared with the accept that uses it and cannot
    /// be cloned itself: `tokio`'s `UnixListener` has no `try_clone`, unlike its std
    /// counterpart.
    listener: Arc<Mutex<Option<Arc<tokio::net::UnixListener>>>>,
}

/// One connected peer: the stream, split so a read never holds up a write.
///
/// The two halves are one socket behind two `Arc`s, and each carries its own
/// half of the codec: a read that returns fewer bytes than a message holds is
/// the codec library's problem, not this file's.
///
/// A lock per direction, which is the point rather than a detail: a session reads and writes at
/// the same time, and one lock for both means a read waiting for the peer holds off the very
/// write the peer is waiting for.
struct UnixLink {
    path: PathBuf,
    read: Mutex<FramedRead<ReadHalf<tokio::net::UnixStream>, MessageCodec>>,
    write: Mutex<FramedWrite<tokio::io::WriteHalf<tokio::net::UnixStream>, MessageCodec>>,
}

impl UnixLink {
    fn new(path: PathBuf, stream: tokio::net::UnixStream) -> Self {
        let (read, write) = tokio::io::split(stream);
        Self {
            path,
            read: Mutex::new(framed_read(read)),
            write: Mutex::new(framed_write(write)),
        }
    }
}

impl UnixSocket {
    /// A socket at `path`, listening.
    ///
    /// Binding is part of making one: an address nothing listens at is not an address a peer can
    /// dial, and every use of this is followed by `bind` or was a caller that forgot to.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn at(path: impl Into<PathBuf>) -> io::Result<Self> {
        let socket = Self {
            path: path.into(),
            listener: Arc::new(Mutex::new(None)),
        };
        socket.bind().await?;
        Ok(socket)
    }

    /// A socket at `path` that is not listening, for a caller that will bind it itself.
    ///
    /// Only for the paths `Transport::new` walks when it finds the standard address taken: it has
    /// to try a bind and see, so it cannot use [`UnixSocket::at`].
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn unbound(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            listener: Arc::new(Mutex::new(None)),
        }
    }

    /// The paths a fresh socket may listen at, in the order to try them.
    ///
    /// `$XDG_RUNTIME_DIR/tuigui.sock` is the address both halves of a session write down, which is
    /// what lets them find each other without a scan; the socket is announced as well, so a peer
    /// reaches it by the announcement rather than by guessing.
    ///
    /// The names after it are for a process that already has a live socket at the standard one —
    /// a second session, or a test runner running tests side by side. Each is announced, so a peer
    /// still dials the address it was given.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn socket_paths() -> impl Iterator<Item = PathBuf> {
        (0..16).map(|n| {
            let name = if n == 0 {
                "tuigui.sock".to_owned()
            } else {
                format!("tuigui-{n}.sock")
            };
            match std::env::var_os("XDG_RUNTIME_DIR") {
                Some(dir) => std::path::Path::new(&dir).join(name),
                // No runtime dir — a container, a test runner — so a directory of this process's
                // own, which keeps a name here from reaching another user's session.
                None => std::env::temp_dir()
                    .join(format!("tuigui-{}", std::process::id()))
                    .join(name),
            }
        })
    }

    /// The path this socket is at.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Bind the socket, so that the address this announces is one that answers.
    ///
    /// Separate from [`Transport::connect`] and [`Transport::accept`] because it has to
    /// happen *before* either: the address is written into an announcement, and a peer that
    /// dials the address of a socket nobody has bound dials nothing.
    ///
    /// A second call is not a rebind, which is what lets a caller be careless about it.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn bind(&self) -> io::Result<()> {
        let mut listener = self.listener.lock().await;
        if listener.is_none() {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // Bind first and clear the file only on failure, because the two states a file at this
            // path can be in need opposite answers and the bind is the one that tells them apart
            // without guessing. A path nobody holds is the ordinary case, and it costs one syscall.
            *listener = Some(Arc::new(match tokio::net::UnixListener::bind(&self.path) {
                Ok(listener) => listener,
                // Something is at the path. A listener still running is a session that must not be
                // stolen — the second entrant takes the next name instead — while a file left by a
                // session that ended refuses connections and is what `sshd` clears under
                // `StreamLocalBindUnlink`. Connecting is what distinguishes them: a live listener
                // answers, a dead one's file refuses.
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                    if tokio::net::UnixStream::connect(&self.path).await.is_ok() {
                        return Err(e);
                    }
                    match std::fs::remove_file(&self.path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(io::Error::new(
                                e.kind(),
                                format!("removing stale {}: {e}", self.path.display()),
                            ))
                        }
                    }
                    tokio::net::UnixListener::bind(&self.path)?
                }
                Err(e) => return Err(e),
            }));
        }
        Ok(())
    }

}

/// A local socket has more bandwidth than any picture needs.
const LOCAL_BANDWIDTH_BPS: u64 = 100_000_000;

#[async_trait::async_trait]
impl Link for UnixLink {
    fn name(&self) -> &'static str {
        NAME
    }

    fn address(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    fn bandwidth_estimate(&self) -> u64 {
        LOCAL_BANDWIDTH_BPS
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(name = "msg.send", skip_all))]
    async fn send(&self, packet: proto::Packet) -> io::Result<()> {
        self.write.lock().await.send(packet).await
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(name = "msg.recv", skip_all))]
    async fn recv(&self) -> io::Result<Option<Message>> {
        match self.read.lock().await.next().await {
            Some(Ok(message)) => Ok(Some(message)),
            Some(Err(e)) => Err(e),
            None => Ok(None),
        }
    }
}

#[async_trait::async_trait]
impl Transport for UnixSocket {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn name(&self) -> &'static str {
        NAME
    }

    /// The socket both halves of a local session agree on, listening.
    ///
    /// Bound here because `to_magic` has to name an address a peer can actually dial: an unbound
    /// socket announces a path nothing answers at. The standard path is tried first, that being
    /// the address two halves of a session find each other by; a process that already has a live
    /// socket there takes the next free name instead, and announces it.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    async fn new() -> io::Result<Self> {
        let mut taken = None;
        for path in Self::socket_paths() {
            let socket = Self::unbound(path);
            match socket.bind().await {
                Ok(()) => return Ok(socket),
                // A listener that is still there. Any other failure is one another name will not
                // fix, so it is the caller's to hear.
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => taken = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(taken.expect("a path was offered"))
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn address(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// A dialer: the socket at the announced path, with nothing listening here.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn from_magic(name: &str, address: &str) -> Option<Self> {
        (name == NAME).then(|| Self::unbound(address))
    }

    /// Dial the path this socket holds, greet, and wait for the answer.
    ///
    /// The greeting is here and not in the caller because the two halves of the handshake
    /// only make sense together: the side that dialed is the side that knows the link is new,
    /// so it greets, and a caller that forgot to would leave the other end waiting forever.
    #[cfg_attr(feature = "tracy", tracing::instrument(name = "msg.connect", skip_all))]
    async fn connect(&self) -> io::Result<Connection> {
        let stream = tokio::net::UnixStream::connect(&self.path).await?;
        let connection = Connection::new(UnixLink::new(self.path.clone(), stream));

        connection
            .send(Message::Ping(proto::packet::Ping {
                label: self.label(),
            }))
            .await?;
        match connection.recv().await? {
            Some(Message::Pong(_)) => Ok(connection),
            Some(other) => Err(io::Error::other(format!(
                "a peer answered the greeting with {other:?}"
            ))),
            None => Err(io::Error::other("a peer never answered the greeting")),
        }
    }

    /// Wait for a peer to dial, answer its greeting, and return the link.
    ///
    /// The mirror of [`Transport::connect`]. The order is fixed here rather than left to a
    /// caller: answering before the greeting arrives would be answering nothing, and reading
    /// after it would be reading a greeting already consumed.
    #[cfg_attr(feature = "tracy", tracing::instrument(name = "msg.accept", skip_all))]
    async fn accept(&self) -> io::Result<Connection> {
        let listener = {
            let guard = self.listener.lock().await;
            guard
                .as_ref()
                .ok_or_else(|| io::Error::other("this socket is not bound"))?
                .clone()
        };
        let (stream, _) = listener.accept().await?;
        let connection = Connection::new(UnixLink::new(self.path.clone(), stream));

        match connection.recv().await? {
            // The greeting. Answering it is what completes the handshake, and until it is
            // answered the other end is still waiting.
            Some(Message::Ping(_)) => {
                connection
                    .send(Message::Pong(proto::packet::Pong {}))
                    .await?;
                Ok(connection)
            }
            Some(other) => Err(io::Error::other(format!(
                "a peer's first message was {other:?}, not a greeting"
            ))),
            None => Err(io::Error::other("a peer connected but never greeted")),
        }
    }

}

impl UnixSocket {
    /// What this transport calls itself, for the greeting.
    ///
    /// The path, because that is what the other end would need to say which socket this is.
    /// The label is logs and nothing else: the name and address are what identify a
    /// transport.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn label(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

#[cfg(test)]
#[path = "../tests/unit/unix.rs"]
mod tests;
