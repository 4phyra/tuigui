//! `gui` — the client of the remote-streaming experiment.
//!
//! Usage (inside a pane spawned by `tui`):
//!   gui <program>           # be found by the server, and draw into its pane
//!
//! The client owns the pane's screen and draws it. What it draws is a widget painted on
//! `stdout`, which `tui` is forwarding: this side never writes the terminal directly, so
//! nothing it does can disturb the width `tui` measures for the pane.
//!
//! The program's *pixels* travel out of band: `tui` paints them onto the real terminal,
//! which is the split that lets a multiplexer show an image it never received. What this
//! side sends is the encoded frames, and the pane is tiled with the anchor that gives them
//! somewhere to be drawn.
//!
//! # The session is a state machine, and the drawing drives it
//!
//! Choosing a socket, dialing it, starting the program and streaming it are the states in
//! [`widget::State`]. Each one is a step that has to await, and each one is also what gets
//! drawn, so the step is driven from the draw: one frame is one step. See
//! [`widget::Session`].

use std::io::Write;

use codecs::CodecId;
use futures::StreamExt as _;
use widget::Session;

pub mod agent;
pub mod client;
mod error;
mod multiplexed_connection;
mod session;
mod stats;
mod tracking;
mod widget;
mod windowing;

pub use error::Error;

/// The name, in the block letters a shell prints when it starts.
///
/// Written once, before anything else and before a terminal is built, so it lands on the
/// screen the terminal keeps rather than on one of the two the client draws: the logs screen
/// anchors its three rows under the cursor, so the name stays above them and scrolls into
/// history exactly as any other output above the pane does.
/// How often a quiet pane is redrawn anyway, so the dock's light keeps breathing.
///
/// A frame is drawn when something asked for one, and an indicator that animates asks for nothing:
/// its brightness comes from the clock, so a pane with no events would sit at one shade forever. A
/// quarter of a second is slow enough that an idle session costs four frames a second rather than
/// sixty, and fast enough that the fade reads as a fade.
const INDICATOR: std::time::Duration = std::time::Duration::from_millis(250);

/// How often a pane with something moving on it is redrawn.
///
/// An animation is advanced by the frame's own length, so its pace is the redraw rate: the tab
/// strip's band walks a fixed number of frames, and a frame every 250ms would step it in four
/// visible jumps. Not zero, because drawing again immediately would advance the animation by
/// nothing at all and spin the loop.
const FRAME: std::time::Duration = std::time::Duration::from_millis(16);

const BANNER: &str = r#"
 ▗   ▘    ▘
 ▜▘▌▌▌▛▌▌▌▌
 ▐▖▙▌▌▙▌▙▌▌
      ▄▌
"#;

mod args_parser;

/// A `gui` command line: the one thing it names.
#[derive(Debug)]
pub enum Gui {
    /// Draw a program's output into the pane `tui` is serving.
    Run(Program),
    /// Drive a running pane from outside it: capture, click, move, type, key.
    Agent(agent::AgentCli),
    /// Print the Agent Skill that documents the control channel, and exit.
    Skill,
}

impl Gui {
    /// Do what this command line asks.
    ///
    /// One entry point, because a session, an agent call and the skill text are the same shape
    /// from here: something that runs and may fail. A caller that printed three reports would be
    /// three places for one failure to be worded differently.
    ///
    /// `stdin` and `stdout` belong to the session alone: an agent call talks to a socket and the
    /// skill is static text, and neither reads the terminal it was started from.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn run(
        self,
        stdin: impl tokio::io::AsyncRead + Send + Unpin + 'static,
        stdout: impl Write + Send + Sync + 'static,
    ) -> Result<(), Error> {
        match self {
            Gui::Run(program) => program.run(stdin, stdout).await,
            Gui::Agent(call) => agent::run(call).await,
            Gui::Skill => {
                print!("{}", agent::SKILL);
                Ok(())
            }
        }
    }
}

/// A program to stream into this pane: the words of its command line, and how to draw it.
///
/// The plain form's arguments, and only its own: with `--agent` or `--skill` the line is
/// something else, and both flags conflict with this group rather than accepting its arguments
/// into a session that will never start.
#[derive(Debug, Clone, clap::Args)]
pub struct Program {
    /// The program to run and draw, with its own arguments.
    ///
    /// The first word is the program; every word after it belongs to the program — its
    /// subcommand, its files, its flags, and its own `--`. Hyphen-taking so its flags
    /// are not read as this command's, trailing so none of them is.
    #[arg(
        required_unless_present_any = ["agent", "skill"],
        trailing_var_arg = true,
        allow_hyphen_values = true
    )]
    pub command: Vec<String>,
    /// The channel this session is reachable over.
    #[arg(long, value_enum, default_value_t = Channel::P2p)]
    pub channel: Channel,
    /// The codec the session streams with.
    #[command(flatten)]
    pub streaming: StreamingOptions,
    /// How much larger the program's own interface should be drawn than a physical pixel.
    ///
    /// The pane is measured in physical pixels and a program lays its interface out in logical
    /// ones; this is what turns one into the other, so a session at 2 asks its program for half
    /// as many units across and the interface comes out twice the size. The program's buffer is
    /// still the pane's size, so it is both larger *and* sharper — the picture is not stretched.
    #[arg(long, default_value_t = 1.25)]
    pub scale: f64,
    /// The refresh rate the session's output advertises, in frames per second.
    ///
    /// A mode carries a size and a rate; this is the rate, and only a client that reads the
    /// output's mode (a fullscreen program choosing a frame clock, a diagnostics tool) sees it.
    /// The stream itself is paced by the pane.
    #[arg(long, default_value_t = 60)]
    pub rr: u32,
    /// The diagnostic switches, which belong to the client.
    #[command(flatten)]
    pub debug: DebugOptions,
}

/// The channel a session is reachable over.
///
/// One choice, not two flags, because the two are alternatives and never together: a
/// session is dialed one way or the other, and a pair of booleans would have a fourth
/// state — both set — that means nothing. An enum makes that state unrepresentable and
/// lets clap reject it rather than this code having to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum Channel {
    /// A QUIC link between two endpoints, each named by a public key.
    ///
    /// The default, because it is the only one that crosses a machine boundary: a
    /// session over ssh, or with the program on a different host, has no shared
    /// filesystem to put a socket on.
    #[default]
    P2p,
    /// A unix socket on one machine.
    ///
    /// The cheaper one, and the one to reach for locally: no relay, no handshake beyond
    /// the greeting, and access enforced by the kernel at `connect` time.
    Unix,
}

/// The codec a session streams with: one choice, because the three are
/// alternatives and never together, and a set of flags would have states that
/// mean nothing. An enum makes those unrepresentable and lets clap reject
/// them rather than this code having to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum CodecChoice {
    /// One GPU-coded picture per frame: no history, no keyframe to wait for.
    Pyrowave,
    // Not offered: RADV advertises DPB and output images as distinct for AV1,
    // which pixelforge cannot decode yet.
    // https://github.com/hgaiser/pixelforge/issues/70
    // Av1,
    /// H.264 on the GPU's video engine: temporally compressed, so a frame
    /// costs less but depends on the ones before it.
    #[default]
    H264,
    /// H.265/HEVC on the video engine: the same shape as H.264, at the sizes
    /// H.264's 4096-pixel encoder limit cannot reach.
    H265,
    /// One still picture per message, on the CPU: the codec for a machine with
    /// no GPU codec for it.
    Jpeg,
}

impl CodecChoice {
    /// The codec id both halves of a session agree on.
    pub fn id(self) -> CodecId {
        match self {
            Self::Pyrowave => CodecId::PyroWave,
            // Self::Av1 => CodecId::Av1,
            Self::H264 => CodecId::H264,
            Self::H265 => CodecId::H265,
            Self::Jpeg => CodecId::Jpeg,
        }
    }

    /// The name this choice has on the command line, for the client process
    /// this one starts: the enum's own name, lowercased.
    pub fn name(self) -> String {
        self.to_string()
    }
}

#[derive(Debug, Clone, Copy, Default, clap::Args)]
pub struct StreamingOptions {
    /// The codec this session streams with.
    #[arg(long, value_enum, default_value_t = CodecChoice::default())]
    pub codec: CodecChoice,
}

impl StreamingOptions {
    /// The codec this session streams with.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn codec(&self) -> CodecId {
        self.codec.id()
    }
}

/// The switches that exist to diagnose a session, not to use one.
///
/// The client's half of the set: what the *sender* can do to make a failure visible. A
/// session has two ends and either can be the reason nothing appears, so each end has its
/// own switches and each stays with the code it changes.
#[derive(Debug, Clone, Copy, Default, clap::Args)]
// A group id of its own: `tuigui` flattens this beside `tui`'s own DebugOptions,
// and clap names a flattened group after the struct — two of them called the
// same thing is a command that refuses to build at all.
#[group(id = "gui-debug")]
pub struct DebugOptions {
    /// Play the runnable again from the start when it ends, forever.
    ///
    /// A clip is short and a session is not, so a run that ends after a few seconds is hard
    /// to look at while something else is being examined, which is the usual case when one
    /// of these switches is needed at all.
    #[arg(long = "dbg-loop-video", hide = true)]
    pub loop_video: bool,
    /// Draw every window's anchor cells on a green background.
    ///
    /// A signature is a random colour, so a test cannot name the cell it must not see. Green is
    /// a colour no program here draws: a green cell is an anchor that was not blanked.
    #[arg(long = "dbg-anchor-greenscreen", hide = true)]
    pub anchor_greenscreen: bool,
    /// Do not ask the terminal for mouse reports.
    ///
    /// The capture is an escape this side writes, and it is on for as long as the alternate screen
    /// is. A terminal that answers a capture with anything of its own is a terminal whose answers
    /// arrive on the pane's input, so a stray sequence there is a stray sequence here.
    #[arg(long = "dbg-no-mouse", hide = true)]
    pub no_mouse: bool,
    /// Never answer the dial the server makes.
    ///
    /// The session never starts: the client sits on the pairing screen with its listener open and
    /// no dial ever answered, which is the state the server's dial path is measured against.
    #[arg(long = "dbg-no-accept", hide = true)]
    pub no_accept: bool,
    /// Draw the pane's own pointer over the windows.
    ///
    /// The pointer is a glyph in one cell, painted over a picture the program did not draw. The
    /// terminal has a pointer of its own, so this is off unless asked for: what it shows is
    /// where *this side* thinks the mouse is, which is a fact about the pane, not about the
    /// program in it.
    #[arg(long = "dbg-pointer", hide = true)]
    pub pointer: bool,
}

impl Program {
    /// Run the session until it ends.
    ///
    /// `stdin` and `stdout` are taken as arguments rather than read from the process: they
    /// are this client's whole interface to the outside world, and passing them in is what
    /// lets the session be driven by a caller that is not a terminal (`tuigui`, or a
    /// test). The caller owns its own runtime, so this is `async` with no runtime of its
    /// own.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn run(
        self,
        stdin: impl tokio::io::AsyncRead + Send + Unpin + 'static,
        stdout: impl Write + Send + Sync + 'static,
    ) -> Result<(), Error> {
        // Before anything can fail, so the first failure is in the log rather than missing
        // from it.
        let log_path = install_logger();
        // Before the first Vulkan context: Intel's ANV driver only advertises
        // video queues when its debug variable opts into them.
        codecs::enable_intel_vulkan_video();
        shared_utils::report::install_report_handler();
        // The pane is reachable by an agent for as long as it exists: the listener is part of a
        // session, not a switch, and a failure to bind it must not take the session down with it.
        // The socket vanishing with the process is the other half of that — an agent that cannot
        // connect is told the GUI is not running, which is true.
        if let Err(error) = agent::start() {
            log::error!("the agent channel is not listening: {error}");
        }
        // Unconditional in a build that carries the profiler: a switch would have to be set
        // before the interesting session started, and the session worth profiling is the one
        // that is not already being profiled. Without the feature this is not compiled at all,
        // so a plain build carries no client and no way to ask for one.
        #[cfg(feature = "tracy")]
        install_tracing()?;
        log::info!(
            "gui {} starting, log at {}",
            self.command[0],
            log_path.display()
        );

        // Drawn to the writer the caller gave, not to `io::stdout()`: the caller is what
        // knows where this pane's screen is, and writing to the process's own stdout would
        // ignore it.
        //
        // Mouse reporting is the reader's protocol, and nothing turns it on by
        // itself: asked for here, through that same writer, once, with
        // crossterm's own capture — SGR encoding under it, no pixel mode.
        //
        // Not asked for yet. While the main screen is up, a captured wheel is a wheel the
        // terminal can no longer use for its own scrolling: the events come to this
        // process instead, and the scrollback above the dock is the terminal's, not
        // something this side can move. So capture follows the screen, and the main screen
        // leaves the wheel alone.
        let mut stdout = stdout;

        // The name, on the terminal's own screen, before either of the two terminals is
        // built: the inline one anchors to the cursor, so writing first is what puts the
        // banner above the dock rather than under it.
        stdout.write_all(BANNER.as_bytes())?;

        // The two terminals and the session they draw are one thing, built before the input thread
        // exists: `Viewport::Inline` asks the terminal where the cursor is, and crossterm reads
        // that answer off stdin itself. A reader holding stdin would take the reply.
        //
        // The dock binds the link this pane announces, and hands it straight back: accepting on it
        // is the run path's, and a transport has one owner.
        let (transport, recv_transport) = tokio::sync::oneshot::channel();
        let session = Session::new(self.channel, self.command.join(" "), transport).await?;
        let mut main_widget = widget::MainWidget::new(session, self.debug.clone().into())?;

        // The output size is the terminal's own, read once: it is the size the session
        // is created at, and the pane's own report is what resizes it from then on.
        //
        // The terminal reports pixels; a session is measured in the logical units its programs
        // lay out in, so the one division by the scale happens here, where the terminal's
        // answer arrives. Everything below the session speaks that number, and the mode the
        // output advertises is it multiplied back.
        let size = shared_utils::resize::logical(output_size()?, self.scale);

        // The terminal is asked for its mouse and keyboard events before the
        // session starts, so nothing typed while it connects is lost.
        //
        // This end owns its own terminal, and its line discipline has to go: with
        // `ECHO` on the kernel writes every keystroke straight back out, and with
        // `ICANON` on nothing is delivered until a newline. Both are invisible to
        // this process until it fixes them, and both are the difference between
        // reading keys and reading the echo of keys.
        // Held for the whole session: dropping it restores the terminal, which is
        // what the name and the lack of an underscore say.
        let _tty = ModeGuard::install()?;

        // The pane's input, as a stream of the bytes that arrive. One line, because a stream of bytes
        // is what the loop's `select!` wants: it is woken by the descriptor rather than by a thread,
        // so a keystroke and a committed window are two answers to the same question.
        let mut stdin = tokio_util::io::ReaderStream::new(stdin);
        let mut parser = termina::Parser::default();

        // The run path and the render path, driven together: the run path owns the program, so its
        // ending ends the session, and this loop owns the pane. The client is pinned outside the
        // loop and polled in place, so a turn of the pane never restarts it.
        // The one `Command` every layer below spawns from, built here because this is where
        // the command line stops being clap's and becomes the process to start: nothing
        // below has to know that it arrived as one list of words. Two statements rather
        // than a chain because `args` hands back `&mut Command`, not the owned value the
        // call needs.
        let mut program = std::process::Command::new(&self.command[0]);
        program.args(&self.command[1..]);
        let (root_initializer, root) = tokio::sync::oneshot::channel();
        let mut client = std::pin::pin!(crate::client::run(
            root_initializer,
            crate::windowing::Options {
                resolution: size,
                default_window_size: (size.0 / 2, size.1 / 2),
                dpi: self.scale,
                refresh_hz: self.rr,
                use_x11: false,
                // The answer the terminal gave this side before the session started: it is what
                // decides whether a key let go of has to be inferred from its silence.
                key_releases_reported: shared_utils::inputs::reports_releases(),
            },
            self.streaming.codec(),
            self.debug.clone(),
            program,
            recv_transport,
        ));
        // Pinned for the reason the client is: an arm's future is dropped when another arm wins,
        // and a receiver moved into that future would be dropped with it — a window that had
        // already arrived, lost. Pinned, the wait's state stays where it is and awaiting it again
        // asks the same question. A receiver is `Unpin`, so this only says out loud where the
        // state lives.
        let mut root = std::pin::pin!(root);
        let mut have_root = false;
        // The first frame is owed: the announcement has to reach the terminal for the other side to
        // find it and dial, and nothing else can happen until it has.
        let mut render_next = true;
        loop {
            // Drawn before the wait, not after it: a frame is owed when a previous turn said so, and
            // waiting first would be a pane that shows nothing while it waits for the hand-over that
            // only the announcement can bring about.
            if render_next {
                render_next = false;
                main_widget.render()?;
                // The frame the session asked to end on is the one just drawn: the screen has been
                // crossed back to the logs one, and there is nothing after it.
                if main_widget.done() {
                    log::info!("run: the session is over");
                    return Ok(());
                }
            }

            // How long this turn waits for something to happen. A pane with something moving on it
            // is redrawn at a frame's pace instead of waiting for the next indicator tick: the
            // animation is advanced by the frame's own delta, so drawing again at once would advance
            // it by nothing and drawing four times a second would step it in quarter-second jumps.
            let wait = match main_widget.is_animating() {
                true => FRAME,
                false => INDICATOR,
            };

            // Each arm answers whether the frame changed: a key or a press can, a motion over a
            // picture that is already drawn cannot, and neither can a window already placed.
            tokio::select! {
                // The program is over, on either half of it: there is nothing left to draw.
                ended = &mut client => {
                    log::info!("run: the client ended");
                    // The program is over, so the stream's screen is over too, whether it
                    // finished or failed. The alternate screen belongs to this side, and the
                    // frame that leaves it has to be drawn here: this arm's future has just
                    // finished, so there is no later turn that could draw it.
                    main_widget.finish();
                    // Two frames, because leaving takes two: the one that asks is drawn on the
                    // screen being left, and only the one after it lands on the logs screen with
                    // the dock's rows blanked. One frame leaves the dock standing over the logs.
                    log::info!("run: the session is over");
                    return ended.and(main_widget.render().and(main_widget.render()));
                }
                // The user asked to stop.
                //
                // The signal's own action would kill this process outright, and a process that is
                // killed runs no destructor: the terminal would stay in the mode this session took
                // it in. So it becomes a normal ending — the same crossing the cross on the dock
                // asks for, which blanks the dock's rows on the way out and leaves nothing of the
                // furniture over the logs.
                //
                // The error is none: being interrupted is what the user asked for, and a session
                // that ended as asked did not fail.
                _ = tokio::signal::ctrl_c() => {
                    log::info!("run: interrupted");
                    main_widget.finish();
                    // Two frames, for the reason the arm above gives: the crossing is the frame
                    // after the one that asks for it.
                    log::info!("run: the session is over");
                    return main_widget.render().and(main_widget.render());
                }
                // A key or a press: this terminal's own bytes, parsed into the events the loop hands
                // to the program's windows and then to the dock. One read per turn, because a read
                // can carry half a sequence and the parser is what says when it has a whole one.
                bytes = stdin.next() => {
                    parser.parse(
                        &bytes
                            .ok_or(std::io::Error::from(std::io::ErrorKind::UnexpectedEof))??,
                        true,
                    );
                    while let Some(event) = parser.pop() {
                        render_next |= main_widget.handle_event(&event)?;
                    }
                }
                // The window the program drew, handed over once, before the first frame.
                root_window = &mut root, if !have_root => {
                    have_root = true;
                    let (window, stdout) = root_window.map_err(|_| {
                        std::io::Error::other("the session ended before the program drew a window")
                    })?;
                    main_widget.from_any_to_windows(window, stdout);
                    render_next = true;
                }
                // A window the program opened or closed. The wait answers with the work that
                // change wants — the stack cannot be changed while what changed it is still being
                // read — so the turn runs it, and a window arriving is always worth drawing.
                // A window the program opened or closed: the turn runs the work that change wants,
                // and tells the root what size the pane is, which only this half can read.
                () = main_widget.step() => render_next = true,
                // Nothing happened, and something on the pane is still moving. A tick rather than a
                // frame clock: it is what keeps the dock's light breathing and a tab's band walking
                // while the user reads rather than types, and it costs a frame only when asked for
                // one — 250ms is fast enough for a slow fade and slow enough to leave an idle pane
                // alone.
                () = tokio::time::sleep(wait) => render_next = true,
            }
        }
    }
}

/// The size of this terminal in pixels, as the session is created at.
///
/// Taken from the terminal itself: the pane's geometry is what the picture is fitted to, so
/// an output sized to it is one the program lays itself out against correctly. The same
/// report is read again on every frame, which is what resizes the session afterwards; this
/// is only the size it starts at, before any frame has been drawn.
///
/// The pixel fields of a terminal's window size are documented as unreliable and often zero
/// — they are a property of the graphics layer, not the tty. A terminal that does not report
/// them is therefore not an error, and one pixel a cell is assumed instead. Returning the
/// reported pixels directly would be `0x0` in that case, and a zero-sized output is not a
/// small window: it is no surface at all, so a program started into it never commits a
/// buffer and never says why.
///
/// The dock's rows are subtracted here rather than later, because they are the one part of the
/// terminal the session never draws into: the pane is the rows above the dock, and a session
/// created at the terminal's full height is three rows taller than the box every frame is
/// placed in.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn output_size() -> std::io::Result<(u32, u32)> {
    let ws = rustix::termios::tcgetwinsize(std::io::stdin()).map_err(std::io::Error::from)?;
    let (cols, total_rows) = (u32::from(ws.ws_col).max(1), u32::from(ws.ws_row).max(1));
    let dock = u32::from(widget::DOCK_HEIGHT);
    let rows = total_rows.saturating_sub(dock).max(1);
    let output = match (u32::from(ws.ws_xpixel), u32::from(ws.ws_ypixel)) {
        (0, _) | (_, 0) => (cols, rows),
        (xpixel, ypixel) => {
            let cell = ypixel / total_rows;
            (xpixel, ypixel.saturating_sub(dock * cell).max(1))
        }
    };
    log::info!(
        "the terminal is {cols}x{total_rows} cells, ({}x{}) pixels, the dock takes {dock} of them, so the session starts at {output:?}",
        ws.ws_xpixel,
        ws.ws_ypixel,
    );
    Ok(output)
}

/// Holds this terminal in the mode the session draws in, and gives it back when dropped.

/// Whether mouse reports arrive in pixels rather than in cells.
///
/// The answer itself lives in [`shared_utils::inputs`], because the pane, the compositor and the
/// windowing side all read it and one fact cannot be kept in three places.
pub(crate) fn pixel_mouse() -> bool {
    shared_utils::inputs::pixel_reports()
}

/// Ask the terminal what it can report, and keep its answers.
///
/// The probes are the terminal's own dialect — `CSI ?1016$p` and `CSI ?u` with their replies.
/// Each set is asked in its own round trip: the reader stops at the device-attributes sentinel,
/// and a terminal that answers the keyboard query after that sentinel would have its answer
/// dropped when the two are asked together.
///
/// Each answer stands alone: a probe that fails is that capability being off, and the other one
/// keeps its own answer. Only a terminal that cannot be opened at all is an error, because then
/// the session has nothing to read and write.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn probe_terminal() -> std::io::Result<()> {
    let tty = scoutty::tty::Tty::open()?;
    let supported = |probes: &[scoutty::probe::Probe], name: &str| -> bool {
        let output = match scoutty::probe::run_probes(
            &tty,
            probes,
            std::time::Duration::from_millis(500),
            false,
        ) {
            Ok(output) => output,
            Err(e) => {
                log::warn!("the terminal did not answer the {name} probe: {e}");
                return false;
            }
        };
        output.results.iter().any(|result| {
            result.name == name && matches!(result.status, scoutty::probe::ProbeStatus::Supported)
        })
    };
    let pixels = supported(&scoutty::probes::modes::probes(), "mouse-sgr-pixels");
    shared_utils::inputs::set_pixel_reports(pixels);
    // The kitty protocol answering at all is what makes a release sayable; the flags it answers
    // with are the ones already pushed, which is nothing before this session pushes its own.
    let releases = supported(&scoutty::probes::keyboard::probes(), "kitty-keyboard");
    shared_utils::inputs::set_reports_releases(releases);
    log::info!(
        "the terminal reports the mouse in pixels: {pixels}, and a key's release: {releases}"
    );
    Ok(())
}

/// Holds this terminal in the mode the session draws in, and gives it back when dropped.
///
/// Two things are taken: the line discipline, because a program that reads keys must see the
/// bytes rather than the kernel's echo of them, and the screen, because the stream is drawn on
/// the alternate one. Both are the device's, so both are switched once and given back once.
///
/// Drop is what gives them back, so it covers an ending that unwinds as well as one that
/// returns. It does not cover `process::exit`, which runs no destructor.
struct ModeGuard {
    /// The line discipline the kernel had before the first key was read.
    original: rustix::termios::Termios,
}

impl ModeGuard {
    /// Take the terminal, and put it back on drop.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn install() -> std::io::Result<Self> {
        let stdin = std::io::stdin();
        let original = rustix::termios::tcgetattr(&stdin).map_err(std::io::Error::from)?;
        let mut raw = original.clone();
        raw.make_raw();
        // `make_raw` clears `ISIG`, which turns `^C` from a signal into a byte.
        // It is put back so `^C` still interrupts this process: the session has
        // no other way out, and a client that cannot be stopped is worse than one
        // that cannot forward an interrupt.
        raw.local_modes.insert(rustix::termios::LocalModes::ISIG);
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &raw)
            .map_err(std::io::Error::from)?;
        // Asked before the reader exists, so the answer is this process's: the probe reads the
        // terminal's reply to its own question, and a reader already holding stdin would take it.
        probe_terminal()?;
        // The keyboard flags and the pixel mouse are asked for by the dock instead: both belong
        // to the alternate screen, and entering it puts them back to what the terminal had.
        Ok(Self { original })
    }
}

impl Drop for ModeGuard {
    /// Give the terminal back as the shell left it: the main screen, no capture, a visible
    /// cursor, and the line discipline the kernel had before the first key was read.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        // The encoding is given back only if it was asked for: a terminal that never heard of it
        // is owed nothing.
        if pixel_mouse() {
            let _ = crossterm::execute!(std::io::stdout(), crossterm::style::Print("\x1b[?1016l"));
        }
        // The flags were pushed, so they are popped rather than cleared: a stack a session
        // borrowed is one it gives back to the state it found.
        if shared_utils::inputs::reports_releases() {
            let _ = crossterm::execute!(std::io::stdout(), crossterm::style::Print("\x1b[<u"));
        }
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::event::DisableMouseCapture,
            crossterm::cursor::Show
        );
        let _ = rustix::termios::tcsetattr(
            std::io::stdin(),
            rustix::termios::OptionalActions::Now,
            &self.original,
        );
    }
}

/// Install the capturer every `log` record goes to, and return where it writes.
///
/// At the bottom of this file because it is small, and here rather than in a module
/// because there is one of it.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn install_logger() -> std::path::PathBuf {
    // One fixed path, so it is the same file every run and can simply be read
    // afterwards. A path per process would mean knowing a pid before the log could
    // be found, which is exactly what is not known when the session is the thing
    // that failed.
    let path = std::path::PathBuf::from("/tmp/tuigui-gui.log");

    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("the log is written to /tmp, which is always there");
    static CAPTURER: std::sync::OnceLock<Capturer> = std::sync::OnceLock::new();
    let capturer = CAPTURER.get_or_init(|| Capturer {
        file: std::sync::Mutex::new(file),
    });
    log::set_logger(capturer).expect("the log is installed once, before anything logs");
    // A panic is the one failure that would otherwise leave nothing behind: its message goes to
    // stderr, which under the pty is the pane the client is drawing on, so it is wiped by the next
    // frame or lost with the terminal. The hook puts the same text in the same file as everything
    // else, and then lets the default hook print it where a terminal would have shown it.
    //
    // The screen is given back first, by ratatui's own restore: a panic inside the alternate
    // screen would otherwise leave the shell drawing where nobody can see it, and that includes
    // the line this hook is about to write.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        ratatui::restore();
        log::error!("panicked: {info}");
        previous(info);
    }));
    // `Debug`, not `Trace`: trace is where `tracing` puts every span enter and exit, so a
    // `trace` level here captures a line per frame per span — gigabytes of them, from every
    // process, into one file. What is wanted from this log is what the client decided, and
    // that is `debug` and above.
    log::set_max_level(log::LevelFilter::Debug);
    path
}

/// Send `tracing`'s spans to the Tracy profiler, so a session can be looked at
/// rather than guessed at.
///
/// The client is the right half to hold it: it is the process that runs the
/// compositor, and a frame is a capture here, an encode here, and a round trip to
/// the server — one timeline with all three on it is the whole point.
///
/// Cheap enough to be unconditional. Tracy's client records into a lock-free
/// ring and a background thread drains it to the profiler, so a span costs a few
/// nanoseconds and nothing at all when no profiler is attached. A switch would
/// have to be set before the interesting session started, which is the one that
/// is not already being profiled.
/// Send `tracing`'s spans to the Tracy profiler, so a session can be looked at
/// rather than guessed at.
///
/// The client is the right half to hold it: it is the process that runs the
/// compositor, and a frame is a capture here, an encode here, and a round trip
/// to the server — one timeline with all three on it is the whole point.
/// Tell the profiler that one frame has been drawn, so its timeline is cut at the same
/// boundary the screen's is.
///
/// Nothing is emitted unless a profiler is attached: `Client::running` is the same check
/// the tracer's own spans make.
#[cfg(feature = "tracy")]
fn frame_mark() {
    if let Some(client) = tracing_tracy::client::Client::running() {
        client.frame_mark();
    }
}

/// Without the profiler there is no frame indicator to emit.
#[cfg(not(feature = "tracy"))]
fn frame_mark() {}

#[cfg(feature = "tracy")]
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn install_tracing() -> std::io::Result<()> {
    use tracing::Level;
    use tracing_subscriber::filter::Targets;
    use tracing_subscriber::layer::SubscriberExt as _;

    // This workspace's crates, and nothing else. A dependency's spans are a wall
    // of zones that answers none of the questions a frame is profiled for, and
    // there are far more of them than there are of ours — enough to bury the
    // picture. Filtered here rather than hidden in the profiler's own UI, so a
    // trace is clean wherever it is opened and however many processes are
    // writing to it.
    let ours = Targets::new()
        .with_target("compositor", Level::TRACE)
        .with_target("wayland", Level::TRACE)
        .with_target("gui", Level::TRACE)
        .with_target("tui", Level::TRACE)
        .with_target("tuigui", Level::TRACE)
        .with_target("tuigui_components", Level::TRACE)
        .with_target("wire", Level::TRACE)
        .with_target("codecs", Level::TRACE)
        .with_target("easytgp", Level::TRACE)
        .with_target("cellcode", Level::TRACE)
        .with_target("cell_map", Level::TRACE)
        .with_target("shared_utils", Level::TRACE)
        .with_target("termputs", Level::TRACE);

    let layer = tracing_tracy::TracyLayer::default();

    // Reported, and not dropped. The client is built by `TracyLayer::default()`,
    // so it starts listening *before* this returns: a profiler connects and then
    // shows an empty timeline whenever no subscriber ever reached the spans.
    //
    // `set_global_default` and **not** `try_init`. `try_init` also installs a
    // bridge that takes over the `log` facade, and this process has already
    // given `log` its own logger — the file every other diagnostic goes to. The
    // bridge refuses to replace it, `try_init` reports that as its own failure,
    // and the tracing subscriber is never installed at all. That is the whole
    // shape of "the profiler connects and there is nothing there".
    //
    // A second call fails here too, which is right: one subscriber per process.
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(ours).with(layer))
        .map_err(|e| {
            log::error!("could not install the profiler: {e}");
            std::io::Error::other(format!("could not install the profiler: {e}"))
        })?;

    // One span, guaranteed, before anything else is instrumented. It answers "is
    // anything reaching the profiler at all", which is the first question when a
    // timeline comes back empty.
    tracing::info!(target: "gui", "profiler installed");
    // And in the file, so the question can be answered without a profiler at all:
    // `gui.log` either says this or says why not.
    log::info!("profiler installed; spans are being sent");
    Ok(())
}

/// The one logger: every record is appended to the log file, and kept for the screen.
///
/// Appended and never truncated, so a session's lines are not lost by the next session and
/// a client that was killed outright still left its log behind.
struct Capturer {
    file: std::sync::Mutex<std::fs::File>,
}

impl log::Log for Capturer {
    // Nothing here is instrumented: `tracing` forwards to `log` (the workspace enables its
    // `log` feature), so a span created inside the logger is logged by the logger —
    // unbounded recursion that overflows the stack at startup.
    fn enabled(&self, _: &log::Metadata) -> bool {
        // Everything. This is one pane's log, and a filter that dropped levels would drop
        // the lines nobody thought to raise.
        true
    }

    fn log(&self, record: &log::Record) {
        if let Ok(mut file) = self.file.lock() {
            // A failure to write is dropped: a diagnostic must not be able to stop what it
            // is describing, and the only place to report it is this file.
            let _ = writeln!(
                file,
                "{}: {}",
                record.level().as_str().to_lowercase(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}
