//! The run path: the session's program, its windows, and the pictures they draw.
//!
//! The other half of the client is the render path ([`crate::widget`]), which owns what a frame is
//! and draws it. This half owns the program: it starts the window session, waits for the window the
//! program drew, hands a `CompositableWindow` over it to whoever is drawing, and then serves every
//! channel that placement carries.
//!
//! # Why the channels are proxied here
//!
//! A `CompositableWindow` is what the compositor places and presses: a size ask goes down it, the
//! input it is typed with comes out, and the windows its program opens arrive through it. Those are
//! the backend's facts, which this half holds, so the placement is made here and its channels are
//! wired to the backend. The compositor never sees a `dyn Compositable`.
//!
//! # Who owns the link
//!
//! The render path binds a transport at startup — the pane's announcement is drawn from it — and
//! hands it over as a oneshot before this half starts. A transport has one owner, and that owner is
//! the side that accepts on it.

use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use codecs::CodecExt as _;
use compositor::CompositableWindow;
use wire::message::{proto, Message};
use wire::transport::Transport;

use crate::multiplexed_connection::MultiplexedConnection;
use crate::windowing::{Compositable, PlatformWindowing, WindowingServer};
use crate::Error;

/// A window being served, as one boxed future.
///
/// Boxed because a window's servant starts the servants of the windows it opens: that shape is a
/// future whose child futures are of its own type, which only a box can express.
/// A window's task ended without an answer: its own panic, or its abort.
fn join_error(e: tokio::task::JoinError) -> Error {
    std::io::Error::other(format!("a window's task ended: {e}")).into()
}

type Proxy = futures::future::BoxFuture<'static, Result<(), Error>>;

/// How long one turn of the window session dispatches for at most.
///
/// A turn is not a wait: it is the session dispatching what has arrived, which is what delivers a
/// key to the program and what lets it commit its next picture.
const STEP: std::time::Duration = std::time::Duration::from_millis(4);

/// Run the session's program to its end.
///
/// `root_initializer` carries the placement for the window the program drew, and the program's
/// output with it: one-shot, because the render path waits for it exactly once, before its first
/// frame. A frame drawn before there is a root window would be a frame of nothing, and the pane
/// would have to be told that a blank is not a failure.
///
/// `transport` is the link the render path already bound and announced: it arrives once, and every
/// window's servant keeps a clone of the connection, so each streams at its own pace.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub async fn run(
    root_initializer: tokio::sync::oneshot::Sender<(CompositableWindow, io::PipeReader)>,
    options: crate::windowing::Options,
    codec: codecs::CodecId,
    debug: crate::DebugOptions,
    program: std::process::Command,
    transport: tokio::sync::oneshot::Receiver<Box<dyn Transport>>,
) -> Result<(), Error> {
    // The scale the session advertises, kept: an agent's picture is measured in the program's own
    // pixels, and the pane's in output ones.
    let dpi = options.dpi;
    let mut windowing = PlatformWindowing::new(options)?;
    windowing.spawn(program)?;
    // The program's own words, for the screen that prints them. Taken once: a pipe has one reader.
    let stdout = windowing
        .take_stdout()
        .ok_or_else(|| io::Error::other("the program started without an output pipe"))?;

    let recv_root = windowing.take_root()?;

    // The link first: the dial is what starts the program, so a dial that never comes is a session
    // that never runs. The announcement has already reached the terminal — the render path drew it
    // before handing this over — so there is something for the other side to have dialed.
    let transport = transport
        .await
        .map_err(|_| io::Error::other("the render path is gone: no link to accept on"))?;
    let connection = if debug.no_accept {
        // Never answer the dial: the process stays on the pairing screen for as long as it
        // lives, which is the state the server's dial path is exercised against.
        std::future::pending().await
    } else {
        transport.accept().await?
    };
    let conn = MultiplexedConnection::new(connection, transport);

    // What the far side says, handed to every servant waiting on it.
    let (rebroadcaster, rebroadcaster_recvr) = tokio::sync::broadcast::channel(64);

    let serve_conn = conn.clone();

    // The window the program draws, and then every window it opens: one future, because the root is
    // simply the first window this session serves. It waits for the root itself rather than the
    // session, so the turn beside it can find the root: a wait holding the session would make the
    // very turn that answers it impossible.
    let mut serve = std::pin::pin!(async move {
        // The root window is every session: one that came and went before this side heard of
        // it leaves nothing to serve, and that is the program being over, not a failure.
        // TEMPORARY: the root is published from here, at the one moment it exists, because the
        // session has no object that owns its windows yet. V2: the session keeps the registry and
        // the channel; nothing is published from a call site. Rewrite, do not extend.
        let Some((placed, servant)) = serve_window(
            recv_root.await?,
            Some(std::sync::Arc::new(std::sync::RwLock::new(None))),
            codec,
            dpi,
            debug,
            serve_conn,
            rebroadcaster_recvr,
        )
        .await?
        else {
            return Ok(());
        };
        root_initializer.send((placed, stdout)).map_err(|_| {
            io::Error::other("the root window was not wanted: the render path is gone")
        })?;
        // Every window of the session, including the root's own: this is the session's whole
        // life. Spawned, not awaited here: each window captures and encodes in its own task, so
        // one window's encode cannot hold up another's frame or the session's own turns.
        //
        // Held in a set rather than a bare handle: this future is dropped when the session ends,
        // and a dropped set aborts its task. A detached servant would keep the link open and keep
        // streaming into a session that is over.
        let mut windows = tokio::task::JoinSet::new();
        windows.spawn(servant);
        match windows.join_next().await {
            Some(ended) => ended.map_err(join_error)?,
            None => Ok(()),
        }
    });

    loop {
        tokio::select! {
            // The session's windows: it is over when the last of them is.
            ended = &mut serve => return ended,
            // What the far side says, handed to every servant waiting on it — except the far side
            // saying something failed. That one is the session's ending, and the servants are what
            // it is about: handing it on would be asking them to fail one by one. It is returned
            // instead, so the draw loop can cross back to the screen it is read on.
            msg = conn.recv() => match msg? {
                Some(Message::Error(proto::packet::Error { message: said })) => {
                    return Err(Error::Reported(said));
                }
                Some(msg) => drop(rebroadcaster.send(msg)),
                None => (),
            },
            // A turn of the session: what dispatches a client's requests and what lets it commit its
            // next picture. Raced against the windows rather than run on a thread, because a session
            // nobody is turning is a program that never draws.
            _ = tokio::time::sleep(STEP) => {
                // A session whose program is over has nothing left to dispatch, and the servants
                // are what outlive it.
                if !windowing.is_running() {
                    return Ok(());
                }
                windowing.advance(STEP);
            }
        }
    }
}

/// Wire one window's channels, and hand back its placement and the servant that answers them.
///
/// Two ends of every channel are made here: the side the compositor writes to, which goes into the
/// placement, and the side this half answers on, which stays inside the servant. Nothing is dropped,
/// because a dropped sender is what a window being over looks like — and this window is not over.
///
/// The announcement is sent first and its answer waited for, because the far side blanks the cells
/// carrying a surface it knows about: a picture placed before that registration exists is a picture
/// behind cells nobody could blank. The wait is safe here because the caller polls the link beside
/// this future, which is what carries the answer.
#[async_recursion::async_recursion]
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
async fn serve_window(
    window: Box<dyn Compositable>,
    // The root's cell, and the marker that this *is* the root: `Some` on the session's first
    // window only. The frame a capture takes is copied in here for an agent to read, so an agent
    // never takes the servo's frame and never needs the window. TEMPORARY until the session owns
    // both; see `run` above.
    agent: Option<Arc<std::sync::RwLock<Option<wire::Frame>>>>,
    codec: codecs::CodecId,
    dpi: f64,
    debug: crate::DebugOptions,
    conn: MultiplexedConnection,
    mut rebroadcaster: tokio::sync::broadcast::Receiver<wire::message::Message>,
) -> io::Result<Option<(CompositableWindow, Proxy)>> {
    // The channels this window's placement is wired to: one per thing the compositor asks of it.
    let (
        (set_size, recv_set_size),
        (input, recv_input),
        (children, new_children),
        (popups, new_popups),
        (close, recv_close),
    ) = (
        flume::unbounded(),
        flume::unbounded(),
        flume::unbounded(),
        flume::unbounded(),
        flume::unbounded(),
    );
    let (force_redraw, recv_force_redraw) = flume::unbounded();
    // The agent's reach into this session is this queue and the cell below: an event it sends
    // arrives exactly where a key from the terminal arrives, and a frame it reads is the copy the
    // loop beside takes.
    if let Some(last) = &agent {
        crate::agent::publish_root(input.clone(), Arc::clone(last), dpi, close.clone());
    }
    let rank = Arc::new(AtomicU32::new(0));
    // The signature this window's cells carry: the id names the image on the far side and is what
    // the pane scans for, so it is minted once here and travels with every frame.
    let anchor = wire::message::SurfaceId::random();

    // A window whose handle is already dead is a window that came and went between the program
    // opening it and this side hearing about it: there is nothing to serve, and nothing wrong.
    let (Some(size), Some(title)) = (window.size_px(), window.title()) else {
        return Ok(None);
    };
    let placed = CompositableWindow {
        set_size,
        size: Arc::new(Mutex::new(size)),
        title: Arc::new(Mutex::new(title)),
        is_popup: window.is_popup(),
        offset_px: window.offset_px(),
        input,
        new_children,
        new_popups,
        close,
        force_redraw,
        rank: rank.clone(),
        render: Box::new(paint_surface(anchor)),
    };

    // Announced before anything is drawn: the far side places a picture on the cells carrying
    // its surface, and a frame for a surface it has never been told about is refused rather
    // than drawn. Said here because this is the first moment the link exists.
    conn.send(Message::OpenWindow(proto::packet::OpenWindow {
        surface: Some(anchor),
        codec: codec as i32,
    }))
    .await?;
    // And the answer is waited for before a cell is drawn. The far side blanks the cells carrying
    // a surface it knows about, and it learns of one by reading this announcement — a different
    // stream from the pty those cells come out of, so nothing else orders the two.
    while !matches!(rebroadcaster.recv().await,
        Ok(Message::WindowCreated(proto::packet::WindowCreated {
            surface: Some(surface),
        })) if surface == anchor)
    {}

    let servant: Proxy = Box::pin(async move {
        // The windows this one's program opened, each already being served.
        let mut futures = tokio::task::JoinSet::new();
        // The box the pane placed this window in, in cells. What a frame reports, because that is
        // where the picture goes: the program's own committed size is a different number — a client
        // may draw at whatever size it chose — and placing by that is a picture that overflows the
        // box it was given.
        //
        // From the size read above rather than from the window: this future is a turn behind, and
        // a window the program closed by then has no size to ask for.
        let mut box_cells = compositor::widgets::cells(size, winsize()?);
        // What this window's pictures are encoded with, built on the first one that has pixels:
        // an encoder is made for a size, and the size is only known once the window has drawn.
        let mut encoder: Option<Box<dyn codecs::Encoder>> = None;
        // How long the pane's last pictures took to be placed, as it last said. `None` until the
        // first word arrives, and a client with no clock sends unpaced — what it did before
        // there was one.
        let mut pace: Option<std::time::Duration> = None;
        // When the next picture may be taken. In the past until the pane says otherwise, which
        // is what unpaced means. A guard on the capture rather than a sleep: a sleep would hold
        // the pointer and the program still while it ran.
        let mut next = tokio::time::Instant::now();
        // This window's frame counter: the pane asserts each frame is one more than the last.
        let mut seq = 0u16;
        // The last picture the window drew, kept so a new link can be shown it without the
        // program having to draw again.
        let mut last_frame: Option<wire::Frame> = None;
        // One receiver kept for the whole loop: a fresh one each select turn would miss a reset
        // that fired while another arm was running.
        let mut reset = conn.reset();
        // How often the link's estimate is handed to the encoder; the estimate itself
        // moves on the congestion controller's own schedule, slower than a frame.
        let mut bandwidth = tokio::time::interval(std::time::Duration::from_secs(1));
        let served = loop {
            tokio::select! {
                biased;
                // The link's capacity changed: the encoder follows it from the next picture.
                _ = bandwidth.tick() => {
                    if let Some(encoder) = encoder.as_mut() {
                        let estimate = conn
                            .bandwidth_estimate()
                            .max(wire::transport::FALLBACK_BANDWIDTH_BPS);
                        encoder.set_bitrate(estimate)?;
                    }
                },
                // A new peer became the active link; reset this window's stream on it.
                changed = reset.changed() => {
                    if changed.is_err() {
                        return Err(io::Error::other("the connection manager is closed").into());
                    }
                    seq = 0;
                    encoder = None;
                    pace = None;
                    conn.send(Message::OpenWindow(proto::packet::OpenWindow {
                        surface: Some(anchor),
                        codec: codec as i32,
                    }))
                    .await?;
                    if let Some(frame) = &last_frame {
                        let bytes = encode(codec, &mut encoder, frame)?;
                        send_frame(
                            &conn,
                            anchor,
                            &mut seq,
                            rank.load(Ordering::Relaxed),
                            box_cells,
                            bytes,
                        )
                        .await?;
                    }
                },
                // The window is over. Breaking with `Ok` is what reaches the `CloseWindow` send
                // after the loop, which is how the pane drops the cells.
                _ = window.wait_exit() => break Ok(()),
                // The pane's own clock, reported after it placed a picture. Every window of the
                // session reads the same channel; a pace another window names is not this one's.
                message = rebroadcaster.recv() => {
                    // A lag is messages the session shed while this window was busy sending:
                    // the next `Pace` is a fresh answer, so there is nothing to recover. Any
                    // other failure is the session's own news being gone, which `?` reports.
                    let message = match message {
                        Ok(message) => message,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(e) => return Err(e.into()),
                    };
                    if let Message::Pace(proto::packet::Pace {
                        surface: Some(surface),
                        micros,
                    }) = message
                    {
                        if surface == anchor {
                            pace = Some(std::time::Duration::from_micros(micros.into()));
                            // One report per picture the pane placed, which is the count the
                            // dock compares with the frames sent.
                            crate::stats::record_placed();
                        }
                    }
                },
                // The compositor asked for a size. The program decides whether it follows: its
                // next commit is the answer, and a window that refused still draws at its own.
                // The box is the pane's pixels and a configure carries logical units, so the one
                // division by the session's scale is here.
                size = recv_set_size.recv_async() => {
                    let Ok(size) = size else { break Ok(()) };
                    box_cells = compositor::widgets::cells(size, winsize()?);
                    window.set_size(shared_utils::resize::logical(size, dpi));
                    // The box the picture goes in is the frame's other half: a window dragged or
                    // resized has moved without drawing, and this is what tells the pane so.
                    if reset.has_changed().unwrap_or(true) {
                        continue;
                    }
                    send_frame(
                        &conn,
                        anchor,
                        &mut seq,
                        rank.load(Ordering::Relaxed),
                        box_cells,
                        None,
                    )
                    .await?;
                }
                // The compositor moved this window: place the last picture without new pixels.
                redraw = recv_force_redraw.recv_async() => {
                    let Ok(()) = redraw else { break Ok(()) };
                    send_frame(
                        &conn,
                        anchor,
                        &mut seq,
                        rank.load(Ordering::Relaxed),
                        box_cells,
                        None,
                    )
                    .await?;
                }
                // The compositor sent input: UI Events, already translated and already placed.
                event = recv_input.recv_async() => {
                    let Ok(event) = event else { break Ok(()) };
                    match event {
                        compositor::Input::Key(key) => window.key_input(key),
                        compositor::Input::Pointer(pointer) => window.pointer_input(pointer),
                    }
                }
                // The program opened another window. It is placed here rather than by the
                // compositor, because placing means wiring channels and only this half has them.
                // `None` is that program being over, which ends this servant on its last frame.
                child = window.recv_new_child() => {
                    let Some(child) = child else { break Ok(()) };
                    let Some((placed, servant)) =
                        serve_window(child, None, codec, dpi, debug.clone(), conn.clone(), rebroadcaster.resubscribe())
                            .await?
                    else {
                        continue;
                    };
                    // A failed send is the compositor having dropped this window's placement: the
                    // window is over, and so is the news of it.
                    (children.send(placed).ok(), futures.spawn(servant));
                }
                // A menu inside this window: placed the same way, announced on its own channel.
                popup = window.recv_new_popup() => {
                    let Some(popup) = popup else { break Ok(()) };
                    let Some((placed, servant)) =
                        serve_window(popup, None, codec, dpi, debug.clone(), conn.clone(), rebroadcaster.resubscribe())
                            .await?
                    else {
                        continue;
                    };
                    (popups.send(placed).ok(), futures.spawn(servant));
                }
                // The compositor asked this window to close. A request: the program is told and
                // decides, and the window it chose to keep is one this keeps serving. A receive
                // that failed is that ask's sender being gone — the pane's placement for this
                // window dropped — which is this window being over, not a session failure.
                asked = recv_close.recv_async() => {
                    let Ok(()) = asked else { break Ok(()) };
                    window.terminate();
                }
                // One of the windows this one opened is over. Nothing to place — the compositor
                // learns it when the child's channel closes — so the news is only that a servant
                // finished.
                Some(ended) = futures.join_next() => ended.map_err(join_error)??,
                // The program committed a picture, and the pane's clock has come round. The
                // period is measured from this capture rather than from the send, so the encode
                // and the send are spent inside it: a picture that arrived early is the one that
                // waited, and one that took longer than the pace goes as soon as it is ready.
                // The wait is inside this arm's future rather than a guard on the branch: a
                // disabled branch is never polled, so nothing would wake the loop when the
                // cooldown ended. Here the timer is the wake, and the capture is what the loop
                // waits on once it has been spent — so a pointer still moves during it.
                captured = async {
                    tokio::time::sleep_until(next).await;
                    let frame = window.capture().await;
                    // The copy an agent reads, made here where the take is: `None` is the window
                    // the session let go, and there is nothing to keep.
                    if let (Some(last), Some(frame)) = (&agent, &frame) {
                        *last.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some(frame.clone());
                    }
                    frame
                } => {
                    let started = tokio::time::Instant::now();
                    // `None` is the window the session has let go, which is this loop's end.
                    let Some(frame) = captured else { break Ok(()) };
                    last_frame = Some(frame.clone());
                    let bytes = encode(codec, &mut encoder, &frame)?;
                    let picture = bytes.is_some();
                    if reset.has_changed().unwrap_or(true) {
                        continue;
                    }
                    send_frame(
                        &conn,
                        anchor,
                        &mut seq,
                        rank.load(Ordering::Relaxed),
                        box_cells,
                        bytes,
                    )
                    .await?;
                    if picture {
                        if let Some(pace) = pace {
                            next = started + pace;
                        }
                    }
                }
            }
        };

        // The window is over, so the far side is told to forget it: its last picture would
        // otherwise stay where it was for the rest of the session.
        conn.send(Message::CloseWindow(proto::packet::CloseWindow {
            surface: Some(anchor),
        }))
            .await?;
        served
    });

    Ok(Some((placed, servant)))
}

/// Encode one picture for the link.
///
/// `None` is a codec holding the frame back: not a failure, and not pixels either — the picture
/// the pane already holds stays in the box. The codec is the session's, passed in: every window of
/// one session streams with the same one.
#[cfg_attr(feature = "tracy", tracing::instrument(skip(codec, encoder, frame)))]
fn encode(
    codec: codecs::CodecId,
    encoder: &mut Option<Box<dyn codecs::Encoder>>,
    frame: &wire::Frame,
) -> Result<Option<Vec<u8>>, Error> {
    let size = frame.size();
    let encoder = match encoder {
        Some(encoder) => encoder,
        None => encoder.insert(codec.to_encoder(size)?),
    };
    let encoded = encoder.encode(frame, false)?;
    Ok((!encoded.is_empty()).then_some(encoded))
}

/// Put one window frame on the wire, and cut the profiler's timeline where it went.
///
/// `bytes` is the encoded picture, or `None` for a frame that only moves the picture — a window
/// resized, dragged, or raised without its program drawing anything. The rank is read by the
/// caller at the moment of sending, so a raise costs no message of its own.
#[cfg_attr(feature = "tracy", tracing::instrument(skip(connection, bytes)))]
async fn send_frame(
    conn: &MultiplexedConnection,
    surface: wire::message::SurfaceId,
    seq: &mut u16,
    rank: u32,
    cells: (u16, u16),
    bytes: Option<Vec<u8>>,
) -> io::Result<()> {
    let payload = bytes.as_ref().map_or(0, |bytes| bytes.len() as u64);
    let message = Message::Frame(proto::packet::Frame {
        surface: Some(surface),
        seq: u32::from(*seq),
        position: Some(wire::message::FramePosition {
            z: rank,
            cols: u32::from(cells.0),
            rows: u32::from(cells.1),
        }),
        bytes,
    });
    conn.send(message).await?;
    *seq = seq.wrapping_add(1);
    // A frame mark is a picture that actually went on the wire: an encode the codec held back
    // leaves a gap here, which is exactly what a missing send looks like on the timeline.
    crate::frame_mark();
    crate::stats::record(payload);
    Ok(())
}

/// The terminal's own report of itself, which is what a picture's size is measured in.
///
/// Under `test-windowing` there is no terminal to ask, so a fixed 80x24 stands in: the scripted
/// window never reads it anyway, but the frame path measures in cells and needs an answer.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn winsize() -> io::Result<rustix::termios::Winsize> {
    if cfg!(feature = "test-windowing") {
        return Ok(rustix::termios::Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 800,
            ws_ypixel: 480,
        });
    }
    rustix::termios::tcgetwinsize(std::io::stdin()).map_err(io::Error::from)
}

/// The three lines shown in a window when the session is not wrapped by `tui`.
const FALLBACK_LINES: [&str; 3] = [
    "This app is not visible because tui! is not running this session.",
    "Run it directly:  tui! gui! <app>",
    "In a multiplexer:  start it as tui! <muxer>, then run gui! <app> inside it.",
];

/// How a window draws itself: its box filled with its own surface signature.
///
/// That signature is not decoration. The far side finds where a picture goes by scanning the pane
/// for these cells, so a window drawn without them is a window nothing can be placed on — the
/// pictures arrive and are dropped for want of an anchor. The message cells carry the same
/// background, so `tui` strips them too; the mark in the top-left corner is what keeps the
/// window findable without it.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn paint_surface(
    surface: wire::message::SurfaceId,
) -> impl Fn(
    ratatui::layout::Rect,
    &mut ratatui::buffer::Buffer,
    &mut compositor::widgets::WindowState,
) + Send
       + Sync {
    move |area, buf, _state| {
        let bg = ratatui::style::Color::Rgb(
            surface.bg().0,
            surface.bg().1,
            surface.bg().2,
        );
        let hint_style = ratatui::style::Style::new()
            .fg(ratatui::style::Color::Rgb(24, 18, 26))
            .bg(bg);
        let marker_style = ratatui::style::Style::new()
            .fg(ratatui::style::Color::Rgb(
                surface.fg().0,
                surface.fg().1,
                surface.fg().2,
            ))
            .bg(bg);
        for row in area.y..area.bottom() {
            for column in area.x..area.right() {
                if let Some(cell) = buf.cell_mut((column, row)) {
                    cell.set_char(' ').set_style(hint_style);
                }
            }
        }
        let margin = |extent: u16| if extent > 2 { 1 } else { 0 };
        let inner = ratatui::layout::Rect {
            x: area.x + margin(area.width),
            y: area.y + margin(area.height),
            width: area.width - 2 * margin(area.width),
            height: area.height - 2 * margin(area.height),
        };
        let lines = ratatui::layout::Rect {
            y: inner.y + inner.height.saturating_sub(3) / 2,
            height: inner.height.min(3),
            ..inner
        };
        ratatui::widgets::Widget::render(
            ratatui::widgets::Paragraph::new(
                ratatui::text::Text::from(
                    FALLBACK_LINES
                        .into_iter()
                        .map(ratatui::text::Line::from)
                        .collect::<Vec<_>>(),
                ),
            )
            .style(hint_style)
            .alignment(ratatui::layout::Alignment::Center),
            lines,
            buf,
        );
        if let Some(cell) = buf.cell_mut((area.x, area.y)) {
            cell.set_char(surface.symbol()).set_style(marker_style);
        }
    }
}

#[cfg(all(test, feature = "test-windowing"))]
#[path = "../tests/unit/frame_backpressure.rs"]
mod frame_backpressure;

#[cfg(all(test, feature = "test-windowing"))]
#[path = "../tests/unit/gone_window.rs"]
mod gone_window;
