//! The agent control channel: an agent drives a running pane from outside it.
//!
//! Both halves speak one service, defined here, and one transport. An agent asks over a
//! length-delimited bincode socket — named by the client's pid — to capture the pane as a PNG,
//! click, type text, or send one key chord; the pane is the one that captures and types.
//! [`client`] is the dialling half, [`server`] the answering one, and [`SKILL`] is what an agent
//! reads first.

pub mod client;
pub mod server;

/// The CLI of `gui agent`: the verbs, and the verb that runs them.
pub use client::{run, AgentCli, SKILL};
/// Serving the channel: the listener a session starts, and the window it answers for.
pub use server::{publish_root, start};

/// The button a click presses.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, clap::ValueEnum,
)]
pub enum Button {
    /// The left button.
    Left,
    /// The right button.
    Right,
    /// The middle button.
    Middle,
}

/// The one thing an agent asks the pane to do.
///
/// One enum rather than one method a verb: what the agent typed is what crosses the wire, and
/// the pane is the side that matches on it — so a new verb is a variant, not a method, a client
/// arm and a server arm that have to be kept in step.
#[derive(Debug, clap::Subcommand, serde::Serialize, serde::Deserialize)]
pub enum Action {
    /// Take one frame and write it out.
    Capture {
        /// Where to write the PNG; a temp file when not given.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Press and release one button.
    Click {
        /// Which button: `left`, `right`, or `middle`.
        button: Button,
        /// Where, as percentages of the picture written `X:Y`; the window's middle when
        /// not given.
        #[arg(value_parser = Position::default())]
        at: Option<Position>,
    },
    /// Type text.
    Type {
        /// The text to type.
        text: String,
    },
    /// Send one key chord.
    Key {
        /// The key, named the way UI Events names it: `KeyC`, `Escape`, `ArrowUp`, `F5`.
        key: String,
    },
    /// Ask the root window to close.
    Exit,
}

/// A place in the picture, written `X:Y` as percentages: `0:0` is the top left corner and
/// `100:100` the bottom right.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Position {
    /// The horizontal percentage.
    pub x: u8,
    /// The vertical percentage.
    pub y: u8,
}

/// One `X:Y` word as a [`Position`]: each half is parsed by clap's own ranged number, so the
/// usage message names the half that is out of range and the pane never sees one that is.
///
/// On `Position` rather than on a parser of its own: the parse carries no state, and any value is
/// as good a handle as a dedicated type.
impl clap::builder::TypedValueParser for Position {
    type Value = Position;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<Self::Value, clap::Error> {
        let word = clap::builder::StringValueParser::new().parse_ref(cmd, arg, value)?;
        let (x, y) = word.split_once(':').ok_or_else(|| {
            clap::Error::raw(
                clap::error::ErrorKind::ValueValidation,
                "expected X:Y, both percentages 0 to 100",
            )
        })?;
        let percentage = clap::value_parser!(u8).range(0..=100);
        Ok(Position {
            x: percentage.parse_ref(cmd, arg, x.as_ref())?,
            y: percentage.parse_ref(cmd, arg, y.as_ref())?,
        })
    }
}
/// The service an agent calls: what the pane offers on its socket.
///
/// The answer is the pane's own outcome as the inner `Result`, and the string is a file the call
/// wrote — a capture's PNG — or nothing for a call that only typed or clicked.
#[tarpc::service]
pub trait Agent {
    /// Do one thing to the pane.
    async fn call(action: Action) -> Result<Option<String>, String>;
}

/// The socket a session listens on: one name per (uid, pid) of the gui client.
///
/// The uid keeps one user's sessions apart; the pid picks the session, so several panes of the
/// same user can run at once without a registry.
pub fn socket_name(uid: u32, pid: u32) -> String {
    format!("tuigui-{uid}-{pid}")
}

#[cfg(test)]
#[path = "../tests/unit/agent.rs"]
mod tests;
