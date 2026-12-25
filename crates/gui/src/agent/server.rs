//! The answering half of the agent control channel.
//!
//! A session listens for as long as it lives. An agent that dials captures the root window and
//! types or points into it. The window is published once, when the program's first window is
//! placed, and held weakly here — a window that is gone is an error the agent is told about, not
//! a handle this side keeps alive.
//!
//! TEMPORARY, and this whole module is the place it shows. The channel is grafted onto a session
//! that was not built for one: the root window reaches this side through a process-wide cell
//! (`publish_root`, called from the client's own startup), the capture it hands out is the servo's
//! single non-consuming *take* — so both readers have to serialize on a mutex passed down from
//! `client::run` — and the socket's lifetime is the process's rather than a session's.
//!
//! V2 is an architectural change, not a refactor of these functions:
//!
//! - The session owns the channel and keeps a registry of its windows, so there is no global and
//!   no window that has to be published at one exact moment to be reachable.
//! - Capture is a source both readers can ask, not a frame one of them takes; the mutex in
//!   `client.rs` exists only because the interface cannot be read twice.
//! - The transport's lifetime is the session's, so a pane that ends takes its socket with it.
//! - The verbs stay one `Action` on the wire, but the reply grows past `Option<String>` once a
//!   capture can be streamed rather than written to a file.
//!
//! Until that exists, extend nothing here: every addition to this shape costs another parameter
//! threaded through the servo.

use std::sync::{Arc, Mutex, OnceLock};

use futures::StreamExt as _;
use interprocess::local_socket::traits::tokio::Listener as _;
use interprocess::local_socket::traits::StreamCommon as _;
use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName as _};
use tarpc::context::Context;
use tarpc::serde_transport;
use tarpc::server::BaseChannel;
use tarpc::server::Channel as _;
use termina::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, Modifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use tokio_serde::formats::Bincode;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use super::{socket_name, Action, Agent, Button, Position};

/// How long one typed character is given before the next is queued.
///
/// A whole word queued at once is drained by one session step, and the client takes the first
/// character and drops the rest. One step apiece is what makes text arrive as typing.
const TYPING: std::time::Duration = std::time::Duration::from_millis(20);

/// What an agent call acts on: the session's own input queue, and the picture it last took.
///
/// No window handle: a call does not take a frame or press a key on a surface, it puts an event
/// where the terminal's own events go and reads a copy of the frame the servo already took. So
/// the channel and the cell are the whole of the agent's reach into the session.
struct Root {
    /// The session's input queue, the same one the terminal's keys arrive on.
    input: flume::Sender<compositor::Input>,
    /// The frame the session last captured, kept by the servo as it captures.
    last: Arc<std::sync::RwLock<Option<wire::Frame>>>,
    /// How many pane pixels one picture pixel is worth: the scale the session advertised.
    dpi: f64,
    /// The compositor's request to close this root window.
    close: flume::Sender<()>,
}
/// Publish what the agent acts on. Called once, when the program's first window is placed.
pub fn publish_root(
    input: flume::Sender<compositor::Input>,
    last: Arc<std::sync::RwLock<Option<wire::Frame>>>,
    dpi: f64,
    close: flume::Sender<()>,
) {
    let mut slot = state()
        .root
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = Some(Root {
        input,
        last,
        dpi,
        close,
    });
}

/// The session's agent side: what one call can reach.
struct State {
    root: Mutex<Option<Root>>,
}

/// The process's one state: the listener and every connection share it.
static STATE: OnceLock<Arc<State>> = OnceLock::new();

fn state() -> &'static Arc<State> {
    STATE.get_or_init(|| {
        Arc::new(State {
            root: Mutex::new(None),
        })
    })
}

/// Start the listener for this process. Called once, from a session.
pub fn start() -> std::io::Result<()> {
    let name = socket_name(rustix::process::geteuid().as_raw(), std::process::id());
    let listener = ListenerOptions::new()
        .name(name.as_str().to_ns_name::<GenericNamespaced>()?)
        .create_tokio()?;
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok(stream) => {
                    tokio::spawn(async move {
                        if let Err(error) = serve(stream).await {
                            log::warn!("agent: turned a connection away: {error}");
                        }
                    });
                }
                Err(error) => log::warn!("agent: accept failed: {error}"),
            }
        }
    });
    Ok(())
}


/// One accepted connection: checked, then served.
///
/// The error is a connection that was turned away, which is this side's answer to make and the
/// caller's to log: nothing in it is worth taking a session down for.
async fn serve(
    stream: interprocess::local_socket::tokio::Stream,
) -> Result<(), crate::error::InternalError> {
    #[cfg(unix)]
    {
        let ours = rustix::process::geteuid().as_raw();
        // Who dialed is the kernel's answer, not the caller's claim: SO_PEERCRED is what the
        // connecting process cannot write.
        let creds = stream.peer_creds()?;
        if creds.euid() != Some(ours) {
            return Err(crate::error::InternalError::AgentForeignUser);
        }
    }
    // Nothing else names the peer on a platform without credentials: the socket's own access
    // control is the boundary there.
    let channel = BaseChannel::with_defaults(serde_transport::new(
        Framed::new(stream, LengthDelimitedCodec::new()),
        Bincode::default(),
    ));
    tokio::spawn(
        channel
            .execute(Arc::clone(state()).serve())
            .for_each(|response| async move {
                tokio::spawn(response);
            }),
    );
    Ok(())
}

/// The window a call acts on, upgraded out of the lock.
fn root() -> Result<
    (
        flume::Sender<compositor::Input>,
        Arc<std::sync::RwLock<Option<wire::Frame>>>,
        f64,
        flume::Sender<()>,
    ),
    String,
> {
    let root = state()
        .root
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let root = root
        .as_ref()
        .ok_or_else(|| "the session has no window to act on".to_string())?;
    Ok((
        root.input.clone(),
        Arc::clone(&root.last),
        root.dpi,
        root.close.clone(),
    ))
}

impl Agent for Arc<State> {
    async fn call(self, _: Context, action: Action) -> Result<Option<String>, String> {
        match action {
            Action::Exit => {
                let (_, _, _, close) = root()?;
                close.send(()).map_err(|error| error.to_string())?;
                Ok(None)
            }
            Action::Capture { out } => {
                let (_, last, _, _) = root()?;
                // A copy of what the session last took: nothing is taken here, so an idle
                // program answers with the picture already on screen.
                let frame = last
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
                    .ok_or_else(|| "the pane has not drawn yet".to_string())?;
                use codecs::Encoder as _;

                let png = codecs::png::Encoder
                    .encode(&frame, false)
                    .map_err(|error| error.to_string())?;
                let path = out.unwrap_or_else(|| {
                    std::env::temp_dir().join(format!("tuigui-{}.png", std::process::id()))
                });
                std::fs::write(&path, png).map_err(|error| error.to_string())?;
                let path = std::fs::canonicalize(&path).map_err(|error| error.to_string())?;
                Ok(Some(path.display().to_string()))
            }
            Action::Click { button, at } => {
                let (input, last, dpi, _) = root()?;
                let (width, height) = last
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .as_ref()
                    .map(wire::Frame::size)
                    .ok_or_else(|| "the pane has not drawn yet".to_string())?;
                let (x, y) = at.map_or((width / 2, height / 2), |at| place(at, (width, height)));
                let (x, y) = pane_pixels(x, y, dpi);
                let button = match button {
                    Button::Left => MouseButton::Left,
                    Button::Right => MouseButton::Right,
                    Button::Middle => MouseButton::Middle,
                };
                for kind in [
                    MouseEventKind::Moved,
                    MouseEventKind::Down(button),
                    MouseEventKind::Up(button),
                ] {
                    // The place is already in the window's pixels; the cell fields the pane's own
                    // vocabulary would carry mean nothing here, and the conversion below takes
                    // the position from `at`.
                    let event = compositor::event_map::pointer(
                        &MouseEvent {
                            kind,
                            column: 0,
                            row: 0,
                            modifiers: Modifiers::NONE,
                        },
                        (f64::from(x), f64::from(y)),
                    )
                    .ok_or_else(|| format!("{kind:?} is not a pointer event"))?;
                    input
                        .send(compositor::Input::Pointer(event))
                        .map_err(|error| error.to_string())?;
                }
                Ok(None)
            }
            Action::Type { text } => {
                let (input, _, _, _) = root()?;
                for c in text.chars() {
                    for kind in [KeyEventKind::Press, KeyEventKind::Release] {
                        let key = KeyEvent {
                            code: KeyCode::Char(c),
                            kind,
                            modifiers: Modifiers::NONE,
                            state: KeyEventState::NONE,
                        };
                        input
                            .send(compositor::Input::Key(compositor::event_map::key(&key)))
                            .map_err(|error| error.to_string())?;
                    }
                    // One character per session step: a whole word queued at once is drained by
                    // one step, and the program reads the first character only.
                    tokio::time::sleep(TYPING).await;
                }
                Ok(None)
            }
            Action::Key { key } => {
                let (input, _, _, _) = root()?;
                let mut chars = key.chars();
                let code = match (chars.next(), chars.next()) {
                    (Some(c), None) => KeyCode::Char(c),
                    _ => return Err(format!("a key is one character: {key}")),
                };
                for kind in [KeyEventKind::Press, KeyEventKind::Release] {
                    let key = KeyEvent {
                        code,
                        kind,
                        modifiers: Modifiers::NONE,
                        state: KeyEventState::NONE,
                    };
                    input
                        .send(compositor::Input::Key(compositor::event_map::key(&key)))
                        .map_err(|error| error.to_string())?;
                }
                Ok(None)
            }
        }
    }
}

/// A place in a picture, as percentages, in the picture's own pixels.
///
/// A click names its place this way so an agent can aim at the middle of anything without
/// knowing what size the window is. `100` is the last pixel, not one past it: a click on an edge
/// is a click on the picture.
fn place(at: Position, (width, height): (u32, u32)) -> (u32, u32) {
    let one = |percent: u8, extent: u32| {
        let last = u64::from(extent.saturating_sub(1));
        (u64::from(extent) * u64::from(percent) / 100).min(last) as u32
    };
    (one(at.x, width), one(at.y, height))
}

/// A place in a picture, as the place in the pane the picture was drawn at.
///
/// A picture is the program's buffer and the pane is the output. The session advertised `dpi` to
/// the program, so one picture pixel covers `dpi` pane pixels — which is the unit the pane's own
/// mouse reports arrive in, and the one the compositor divides the surface scale back out of.
fn pane_pixels(x: u32, y: u32, dpi: f64) -> (u32, u32) {
    let one = |value: u32| {
        (f64::from(value) * dpi)
            .round()
            .clamp(0.0, f64::from(u32::MAX)) as u32
    };
    (one(x), one(y))
}

#[cfg(test)]
#[path = "../../tests/unit/agent_server.rs"]
mod tests;
