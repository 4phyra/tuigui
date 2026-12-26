//! The conversation between a server and its client.
//!
//! The messages are defined in `proto/message.proto` and generated with `prost`. `Message` is the
//! body a peer speaks, and `Packet` wraps one body for the wire; [`crate::transport`] owns the
//! length prefix and byte-stream framing.

pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/tuigui.rs"));
}

pub use proto::packet::{CodecId, FramePosition, Message, SurfaceId};

impl From<Message> for proto::Packet {
    fn from(message: Message) -> Self {
        Self {
            message: Some(message),
        }
    }
}

impl std::fmt::Display for CodecId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Av1 => "Av1",
            Self::H264 => "H264",
            Self::H265 => "H265",
            Self::PyroWave => "PyroWave",
            Self::Jpeg => "Jpeg",
        };
        f.write_str(name)
    }
}

/// The background reserved for a window's anchor cells.
pub const ANCHOR_BG: (u8, u8, u8) = (255, 105, 180);

/// Glyphs that no program draws by accident: block elements and geometric shapes, nowhere near
/// the ASCII a terminal UI is made of.
const ANCHOR_SYMBOLS: &[char] = &[
    '░', '▒', '▓', '█', '▀', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '▉', '▊', '▋', '▌', '▍', '▎', '▏',
    '▐', '▔', '▕', '▖', '▗', '▘', '▙', '▚', '▛', '▜', '▝', '▞', '▟', '◧', '◨', '◩', '◪', '⬒', '⬓',
    '⬔', '⬕', '◆', '◇', '○', '●', '□', '■', '△', '▲', '▽', '▼', '◀', '▶', '◁', '▷',
];

impl SurfaceId {
    /// A surface id from its terminal glyph and RGB colours.
    pub const fn new(symbol: char, fg: (u8, u8, u8), bg: (u8, u8, u8)) -> Self {
        Self {
            symbol: symbol as u32,
            fg_r: fg.0 as u32,
            fg_g: fg.1 as u32,
            fg_b: fg.2 as u32,
            bg_r: bg.0 as u32,
            bg_g: bg.1 as u32,
            bg_b: bg.2 as u32,
        }
    }

    /// The terminal glyph, validated as one Unicode scalar value.
    pub fn symbol(&self) -> char {
        char::from_u32(self.symbol).expect("validated surface symbol")
    }

    /// The foreground as R, G, B, validated as bytes.
    pub fn fg(&self) -> (u8, u8, u8) {
        (
            u8::try_from(self.fg_r).expect("validated foreground red"),
            u8::try_from(self.fg_g).expect("validated foreground green"),
            u8::try_from(self.fg_b).expect("validated foreground blue"),
        )
    }

    /// The background as R, G, B, validated as bytes.
    pub fn bg(&self) -> (u8, u8, u8) {
        (
            u8::try_from(self.bg_r).expect("validated background red"),
            u8::try_from(self.bg_g).expect("validated background green"),
            u8::try_from(self.bg_b).expect("validated background blue"),
        )
    }

    /// A surface id, made fresh.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn random() -> Self {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(n);
        let a = hasher.finish();

        Self::new(
            ANCHOR_SYMBOLS[(a % ANCHOR_SYMBOLS.len() as u64) as usize],
            colour(a ^ 0x9e37_79b9_7f4a_7c15),
            ANCHOR_BG,
        )
    }

    /// Whether `symbol` is one of the glyphs reserved for anchor cells.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn is_anchor_symbol(symbol: char) -> bool {
        ANCHOR_SYMBOLS.contains(&symbol)
    }

    /// Whether `cell` is one of this surface's cells.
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
        self.symbol() == symbol && self.fg() == (fr, fg_, fb) && self.bg() == (br, bg_, bb)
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
    (
        value[0].clamp(1, 254),
        value[1].clamp(1, 254),
        value[2].clamp(1, 254),
    )
}

#[cfg(test)]
#[path = "../tests/unit/message.rs"]
mod tests;
