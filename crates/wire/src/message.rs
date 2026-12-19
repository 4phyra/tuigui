//! The conversation between a server and its client.
//!
//! Deliberately small: this is the *shape* of the exchange — what either side may say —
//! and it should be readable in one screen. The bulk is a `Frame`; this carries the state.
//!
//! Three things can be said:
//!
//! ```text
//!   server ──▶ Ping(label)   the link is up: here is who you are talking to
//!   client ──▶ Pong          I got it, and this session is one I am part of
//!   server ──▶ Frame         one frame of whatever the peer asked to see
//!   server ──▶ Pace(micros)  how long this pane's last pictures took to place
//!   either ──▶ Error         something failed; the peer decides what to do
//! ```
//!
//! Two of them are about more than one window. `OpenWindow` says a window exists and which cells
//! it draws into; `CloseWindow` says it is gone. The stacking order is the order those arrive in,
//! which is why nothing carries a z index to keep in step. `CompositorRequest` is the way back
//! down: the server asks the compositor to act, and the client that owns it forwards the request.
//!
//! The pair is a handshake, not a formality. `Ping` is how the client learns its
//! request was *accepted* — a different fact from its socket being open, since a
//! transport can connect and the session still refuse it — and it carries the
//! label so the client can say which session it landed in. `Pong` is what makes
//! the server's side of the link *established*: a client that never answers is
//! attached but not part of the session, and the server can tell the two apart.
//!
//! On the wire a message is its rkyv archive: the enum's own shape, serialized
//! and read back with validation. What used to be a hand-rolled tag byte is the
//! enum's variant index now, and nothing here describes how bytes travel — that
//! is the codec in [`crate::transport`].

use crate::CodecId;
use rkyv::rancor;

/// Where a window's frame sits, and how big it is: the stacking rank and the box, in cells.
///
/// One struct rather than loose fields because it travels: inside `Message::Frame`, and inside
/// a picture's recollection of the frame it was last placed under, which is what lets a picture
/// be put back without a frame from the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct FramePosition {
    /// Stacking rank: 0 is behind everything, larger is closer to the user.
    pub z: u32,
    /// The window's box in terminal cells — the size to *scale the picture to*, which is what
    /// `c`/`r` mean on a placement. Not pixels: `w`/`h` name a source rectangle to crop the
    /// image by, so a far side sending the capture's pixel size there draws the picture at its
    /// own size inside a box of a different one — small windows enlarged, large ones shrunk, and
    /// nothing to say why. Only the side with the window knows its box, and only in cells: the
    /// compositor decides where a window sits on the pane, and the pane is a grid.
    pub cols: u32,
    /// And how tall the box is, likewise.
    pub rows: u32,
}

/// One message between a server and its client.
#[derive(Debug, Clone, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum Message {
    /// The server accepted this client and it may start.
    ///
    /// Carries the transport's own label for the link ("unix-socket : 3f9a1c2b"),
    /// which the client shows so a user can tell one session from another. It is
    /// a label, not an address: the server writes what its transport calls itself
    /// rather than reformatting anything here.
    Ping(String),
    /// The client's answer, once it is drawing.
    ///
    /// Says nothing itself: the fact that a `Pong` arrived is the whole content,
    /// and it is what tells the server this client is really in the session rather
    /// than a connection that went quiet.
    Pong,
    /// One frame, in whatever the transport carries.
    ///
    /// Opaque here on purpose: a transport that had to understand a frame's internals could not
    /// carry one it had never heard of. What it does name is the window the frame belongs to,
    /// because a session holds more than one and a decoder is per window: without the surface
    /// there is no way to know which stream this stretch continues.
    ///
    /// Sent once per window per frame whether or not there are new pixels: the box and the rank
    /// are what place the picture, and they change without the picture changing — a window being
    /// dragged moves while its program draws nothing. `bytes` of `None` is therefore a placement
    /// of the picture the far side already has.
    Frame {
        /// The cells of the window this frame draws.
        surface: SurfaceId,
        /// This window's frame counter: the first is 0, and every one after it is the one
        /// before plus one, wrapping.
        ///
        /// Incremented by the client per window, not per session — each window is its own
        /// stream. The server asserts the next frame is exactly one more, so a frame that was
        /// lost or reordered on the link is a failure rather than a picture placed out of turn.
        seq: u16,
        /// Where and how big this frame is: the rank and the box. The two change without
        /// the picture changing — a window being dragged moves while its program draws
        /// nothing — which is what makes it a separate thing from the pixels.
        position: FramePosition,
        /// The codec's bytes, opaque to the link.
        ///
        /// `None` when the program drew nothing since the last frame, or when the codec is
        /// holding a frame back: the picture the far side already has is what belongs in this
        /// box. Not an empty vec — the two cases mean the same thing here, and `Some(vec![])`
        /// would be a third one to answer for.
        bytes: Option<Vec<u8>>,
    },
    /// Something failed.
    ///
    /// Carries a string rather than an [`io::Error`] because the peer that
    /// receives it is on another machine, and an `ErrorKind` from *there* would
    /// name a condition that does not exist *here*. The text is for a human.
    Error(String),
    /// A request from the server to the compositor inside the client.
    ///
    /// The compositor is what owns the window tree, so anything that has to
    /// reach a window — input aimed at one, a configure, a close — is asked for
    /// here rather than decided by the server. The variant carries the request;
    /// the client forwards it and the compositor answers.
    CompositorRequest(CompositorAddressible),
    /// A window opened, and draws into these cells from now on.
    ///
    /// The **only** thing that brings a window into being: the surface is registered, the box its
    /// cells occupy is where its picture goes, and a frame naming it is one the server can place.
    /// Sent when the window is ready to be drawn, not when the connection opens — a window with
    /// nothing in it is one the server has nothing to say to.
    OpenWindow {
        /// The signature this window draws into, and the name it is placed under.
        surface: SurfaceId,
        /// The codec this window's frames are in.
        ///
        /// Carried here rather than announced once per session because it belongs to the window:
        /// two windows are two streams, and a program that opens its second one in another codec
        /// would otherwise either re-announce for the whole session or be silently mis-decoded.
        codec: CodecId,
    },
    /// A window closed. Its cells are gone, so nothing has to be said about those.
    CloseWindow {
        /// The signature the window drew into.
        surface: SurfaceId,
    },
    /// The server has registered this window's surface, and its cells may be drawn.
    ///
    /// The answer to [`Message::OpenWindow`], and the reason it exists at all: the cells carrying a
    /// surface are blanked by the side that owns the terminal, so a cell it has never been told
    /// about is a cell it cannot blank. The two sides read different streams — the client draws
    /// into the pty, the server reads the link — and nothing but this message orders them. Waiting
    /// for it before drawing the first cell is what makes the registration happen first.
    WindowCreated {
        /// The signature the server now knows to blank.
        surface: SurfaceId,
    },
    /// How long this pane's pictures take to place, so the client can space the next one.
    ///
    /// Measured on the side that places, which is the only side that knows: its own clock,
    /// not an estimate of the link's. A faster pane reports a shorter time and the client
    /// speeds up; a slower one reports a longer time and the client waits, so it can never
    /// be more than one frame ahead of the pane. The client's only use for it is spacing the
    /// next frame — nothing here is a fact about the picture, and nothing keeps a history of
    /// it.
    Pace {
        /// The cells of the window this pace is about: two windows are two streams, and
        /// their pictures need not take the same time to place.
        surface: SurfaceId,
        /// How long the last pictures on this surface took to place, averaged.
        ///
        /// Microseconds, not a `Duration`: on the wire this is one integer, and a `Duration`
        /// would raise the alignment of the whole archive for a number whose unit is known.
        micros: u32,
    },
}

/// The background reserved for a window's anchor cells.
///
/// The server blanks any cell carrying this colour before it reaches the terminal, and scans
/// every such cell for a window's position — whether or not that window has been announced yet.
/// The foreground and symbol still identify the window.
pub const ANCHOR_BG: (u8, u8, u8) = (255, 105, 180);

/// Glyphs that no program draws by accident: block elements and geometric shapes, nowhere near
/// the ASCII a terminal UI is made of.
const ANCHOR_SYMBOLS: &[char] = &[
    '░', '▒', '▓', '█', '▀', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '▉', '▊', '▋', '▌', '▍', '▎',
    '▏', '▐', '▔', '▕', '▖', '▗', '▘', '▙', '▚', '▛', '▜', '▝', '▞', '▟', '◧', '◨', '◩', '◪',
    '⬒', '⬓', '⬔', '⬕', '◆', '◇', '○', '●', '□', '■', '△', '▲', '▽', '▼', '◀', '▶', '◁',
    '▷',
];

/// The signature a window's cells carry: a symbol, a foreground and a background.
///
/// The cell *is* the identity, which is what makes a window findable by looking at
/// the screen rather than by being told where it is. The background is the reserved
/// [`ANCHOR_BG`]; the foreground and symbol are random, so two windows cannot collide by
/// accident.
///
/// `Hash` because it is a map key on both sides: the gui looks a window's layout up by
/// it, and the server looks a decoder up by it.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct SurfaceId {
    /// The character drawn in every cell of the window.
    pub symbol: char,
    /// The foreground those cells are drawn in.
    pub fg: (u8, u8, u8),
    /// The background behind them.
    pub bg: (u8, u8, u8),
}

impl SurfaceId {
    /// A surface id, made fresh.
    ///
    /// The foreground and symbol are random so a window cannot be mistaken for ordinary content
    /// and two windows cannot collide by accident; the background is the reserved [`ANCHOR_BG`].
    /// The entropy comes from `RandomState`, which the process seeds from the OS, mixed with a
    /// counter so two calls in the same nanosecond still differ.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn random() -> Self {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(n);
        let a = hasher.finish();

        SurfaceId {
            symbol: ANCHOR_SYMBOLS[(a % ANCHOR_SYMBOLS.len() as u64) as usize],
            fg: colour(a ^ 0x9e37_79b9_7f4a_7c15),
            bg: ANCHOR_BG,
        }
    }

    /// Whether `symbol` is one of the glyphs reserved for anchor cells.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn is_anchor_symbol(symbol: char) -> bool {
        ANCHOR_SYMBOLS.contains(&symbol)
    }

    /// Whether `cell` is one of this surface's cells.
    ///
    /// Both colours must be true colour to compare: a palette index names whatever
    /// the terminal has in that slot, which is not a fact a surface carries, so an
    /// indexed or default colour matches nothing.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn matches(&self, cell: &cell_map::Cell) -> bool {
        let cell_map::Cell {
            symbol,
            fg: cell_map::CellColor::Rgb(fr, fg_, fb),
            bg: cell_map::CellColor::Rgb(br, bg_, bb),
        } = *cell
        else {
            return false;
        };
        self.symbol == symbol && self.fg == (fr, fg_, fb) && self.bg == (br, bg_, bb)
    }
}

/// A colour from `seed`, kept away from the extremes so a surface never looks like a
/// plain default cell.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn colour(seed: u64) -> (u8, u8, u8) {
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(seed);
    let value = hasher.finish().to_le_bytes();
    // 1..=254: never a pure black or a pure white, both of which read as "no colour".
    (
        value[0].clamp(1, 254),
        value[1].clamp(1, 254),
        value[2].clamp(1, 254),
    )
}

/// A request from the server down to the compositor.
///
/// The channel exists before its content does: the server is the side that
/// knows what a user asked for, and the compositor is the side that can act on
/// it, so the shape of the request belongs here and the handling belongs there.
/// Nothing is handled yet — the first request is the one a window-targeted input
/// needs, and it is added when the routing that uses it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum CompositorAddressible {
    /// A request with nothing behind it, for the path to be built on.
    Noop,
}

impl Message {
    /// The bytes to put on the wire: this message's rkyv archive.
    ///
    /// # Errors
    ///
    /// Fails when rkyv cannot serialize the message, which a message made of a
    /// string and bytes does not do; the error is carried rather than swallowed
    /// because a serializer that fails is a bug worth naming.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn to_bytes(&self) -> Result<Vec<u8>, rancor::Error> {
        Ok(rkyv::to_bytes::<rancor::Error>(self)?.to_vec())
    }

    /// Parse the bytes of one message.
    ///
    /// Takes the whole message, not a slice of a stream: a partial one is not a
    /// message, and returning `Ok(None)` for it here would make every caller
    /// re-implement the same "am I holding enough yet" logic. That logic is the
    /// codec's now; this is what runs once the codec holds all of it.
    ///
    /// # Errors
    ///
    /// Fails when the bytes are not an archive of a message — garbage, a
    /// truncated one, or one from a peer speaking a different shape of this
    /// enum. Validation runs before the bytes are believed.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, rancor::Error> {
        rkyv::from_bytes::<Self, rancor::Error>(bytes)
    }
}

#[cfg(test)]
#[path = "../tests/unit/message.rs"]
mod tests;
