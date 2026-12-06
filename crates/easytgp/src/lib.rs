//! Terminal graphics protocol (TGP): the wire format used to stream
//! pixel data into a graphics-capable terminal.
//!
//! # On dead-code warnings
//!
//! `dead_code` is allowed crate-wide rather than item by item. What it hides is of two
//! kinds, and neither is a mistake: a field that exists to keep a value alive for its side
//! effect, which the compiler cannot see; and API surface for work that is described but not
//! yet wired (`a=f` frame composition, the timing a `SyncData` is meant to carry).
//!
//! Crate-wide rather than per item because the list changes as that work lands, and a note
//! per item would be a second thing to keep in step. If a warning of a different kind ever
//! appears, it is not covered by this and should be fixed.

#![allow(dead_code)]

use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    future::{poll_fn, Future},
    io::{BufReader, Cursor, Read},
    pin::{pin, Pin},
    sync::{Arc, Mutex},
    task::Waker,
    thread::JoinHandle,
    time::Duration,
};

use idalloc::Slab;
use image::RgbImage;
use itertools::Itertools;

// TODO: https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders
// TODO: https://sw.kovidgoyal.net/kitty/graphics-protocol/#relative-placements
// TODO: https://sw.kovidgoyal.net/kitty/graphics-protocol/#usage-hints
// TODO: Compression
// TODO: User-implemented full-recovery crate
// TODO: Notifications of the bottleneck.
// TODO: Better api to create fast placements
// TODO: Edit images
// TODO: Unicode placeholders

mod id {
    use crate::Id;
    use idalloc::Slab;
    use static_init::dynamic;

    /// The id slab.
    ///
    /// The termios work that used to live here has moved to [`Controller`], which is
    /// the one call where a caller hands over its terminal; doing it here meant it
    /// ran on whatever thread first touched the slab.
    ///
    /// The screen clear that used to live here has gone for the same reason, and it
    /// was worse. It ran on allocation — the first image, not a moment the caller
    /// chose — and it was `2J` *and* `3J`: the visible screen and the scrollback
    /// behind it. A library cannot erase the screen of the process that hosts it,
    /// and this one is hosted by programs that draw a whole interface of their own
    /// around what it transmits. A caller that wants a bare screen asks for one.
    #[dynamic]
    static mut I: Slab<Id> = {
        let mut slab = Slab::<Id>::new();
        // skip 0 as an id.
        slab.next();
        slab
    };

    /// Allocate the next unique image/placement id.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn alloc() -> Id {
        I.write().next()
    }

    /// Reclaim an id for reuse.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn free(id: Id) {
        I.write().free(id);
    }
}

/// Dedicated TGP writer: consumes fully-formed escape sequences off a channel
/// and writes + flushes them. Keeping this off the calling thread means the
/// pty-write stall (terminal decoding slower than we produce) can't block frame
/// encoding/comparison — the two overlap. One thread + one channel preserves
/// FIFO order, which kitty needs for its single-loading-slot rule.
mod writer {
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    /// Escape sequences produced but not yet flushed to the pty.
    ///
    /// Written on the calling thread now, so this only ever reports a batch in progress: it is
    /// kept because it is what a caller watches to see whether the terminal is keeping up.
    pub(crate) static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);

    /// Where escapes go. Unset means this process's stdout, which is right when the renderer owns
    /// the terminal. A wrapper that draws the same terminal installs its own writer here, so the
    /// escapes and its own bytes are one stream in one order.
    static OUT: OnceLock<Mutex<Box<dyn Write + Send>>> = OnceLock::new();

    /// Direct every later escape to `out`.
    ///
    /// Call it **once per process**: the destination is global because a command can be built and
    /// sent without reaching the controller that made it, so there is one writer and one place to
    /// configure it. Moving it mid-stream would split one image's escapes across two destinations.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn set_sink(out: Box<dyn Write + Send>) -> bool {
        OUT.set(Mutex::new(out)).is_ok()
    }

    /// Write one escape, and flush it, on the calling thread.
    ///
    /// Synchronously, and not through a queue drained by another thread. A queue is right for a
    /// caller that owns the terminal and only wants encoding to stay off the write path, but it is
    /// wrong for a caller that then **waits for the terminal's answer**: the request would still
    /// be sitting in the queue while the wait begins, so nothing has been asked and the only
    /// possible outcome is a timeout. Writing here means the escape is on the wire before the
    /// future that awaits its acknowledgement exists.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn send(bytes: Vec<u8>) {
        IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        match OUT.get() {
            Some(out) => {
                let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
                let _ = out.write_all(&bytes);
                let _ = out.flush();
            }
            None => {
                let mut out = io::stdout();
                let _ = out.write_all(&bytes);
                let _ = out.flush();
            }
        }
        IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Number of escape sequences produced but not yet flushed to the pty.
/// Rising values mean the terminal is decoding slower than we produce.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn writer_in_flight() -> u64 {
    writer::IN_FLIGHT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Direct every later escape to `out`.
///
/// Call it **once per process**: the destination is global because a command can be built and
/// sent without reaching the controller that made it, so there is one writer and one place to
/// configure it. `false` means it was already set, which is what a second call gets.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn set_sink(out: Box<dyn std::io::Write + Send>) -> bool {
    writer::set_sink(out)
}

/// Something an error can hand back so the caller can rebuild it.
///
/// `Sync` as well as `Send`: a failure is put into a `miette::Report`, which requires
/// `Sync`, and an error that could not be reported would be one the caller has to stringify
/// — losing the type it needs to recover. Nothing here is shared across threads at once; the
/// bound is what the reporting machinery asks of every error it draws.
pub trait Restorable: std::fmt::Debug + Send + Sync {
    fn restore(&mut self, renew_dependents: bool) -> Res<()>;
    // fn renew_one();
}

#[static_init::dynamic]
static mut R: ReplyRouter = ReplyRouter {
    ..Default::default()
};

type Marker = u32;

#[derive(Default)]
struct ReplyRouter {
    pending: HashMap<Marker, Waker>,
    ready: HashMap<Marker, Option<Message>>,
}

impl ReplyRouter {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn start(stdin: impl std::io::Read + Send + 'static) -> JoinHandle<()> {
        Self::start_forwarding(stdin, std::io::sink())
    }

    /// Like [`ReplyRouter::start`], but the bytes that are *not* a reply are
    /// written to `forward` instead of being dropped.
    ///
    /// A terminal's replies arrive on the same descriptor as the keyboard, so a
    /// wrapper that owns that descriptor cannot simply hand it over: its own
    /// acknowledgements would be read as keystrokes by the command. Parsing here
    /// and passing on everything else is what splits one stream into the two
    /// things it actually carries, and `io::sink()` is what makes the ordinary
    /// path the same code with nowhere to put the extra bytes.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn start_forwarding(
        stdin: impl std::io::Read + Send + 'static,
        mut forward: impl std::io::Write + Send + 'static,
    ) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let mut buf = BufReader::new(stdin)
                .bytes()
                .map_while(Result::ok)
                .peekable();

            let mut last = None;
            while let Some(reply) = Message::parse_next_with(&mut buf, &mut forward) {
                let iv = reply.get_from_key('i');
                if let Some(marker) = &iv {
                    let marker: u32 = marker.parse().unwrap();
                    let mut r = R.write();

                    if let Some(waker) = r.pending.remove(&marker) {
                        let attached = last.take();
                        r.ready.insert(marker, attached);
                        waker.wake();
                        id::free(marker);
                        continue;
                    }
                }
                last = Some(reply);
            }
        })
    }
}

#[derive(Debug)]
pub struct Reply {
    // ident: CommandIdent,
    message: Option<Message>,
    /// The command this answers.
    ///
    /// A terminal's answer names nothing: `ENOENT: image not found` is the same
    /// sentence whether a transmit or a placement was refused. The command is
    /// carried beside it so the refusal can say what was asked for and with what
    /// arguments.
    diagnostic: Diagnostic,
}

impl From<Reply> for Result<Reply, TGPError> {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn from(mut value: Reply) -> Self {
        let Some(payload) = value.message.as_mut().and_then(|msg| msg.payload.take()) else {
            return Ok(value);
        };

        match str::from_utf8(&payload)? {
            "OK" => Ok(value),
            terminal_reply => Err(TGPError::Unknown {
                terminal_reply: terminal_reply.to_string(),
                diagnostic: value.diagnostic,
            }),
        }
    }
}

/// Report a reply this library could not interpret.
///
/// The reply path cannot return an error: a [`PendingTransfer`] is a `Future`
/// whose `Output` is an image, so a malformed reply cannot become an `Err`
/// without changing the type of every transmit. A span keeps it visible in the
/// profiler and in a log, which matters because the alternative is an image
/// whose cells silently draw nothing. Never to stderr: this runs inside a pane
/// the session is drawing, so a line there is a line over the picture.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn log_reply_error(message: &str) {
    tracing::warn!("easytgp: {message}");
}

/// How long a drop waits for a transmit's answer before leaving the picture where it is.
///
/// Short on purpose: the wait is in the way of the next frame, and an answer that has not
/// arrived by now belongs to a terminal that will not be heard from in time either. The
/// price of giving up is a stale picture on the screen; the price of waiting is every frame
/// behind this one.
const DROP_WAIT: Duration = Duration::from_millis(100);

/// A future that resolves after `delay`.
///
/// The crate has no runtime and does not take one: a thread sleeping once is the clock for
/// the one wait that has to be bounded, and it is only started when a picture is being torn
/// down with nobody waiting for it.
fn after(delay: Duration) -> impl Future<Output = ()> {
    let (done, wait) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        let _ = done.send(());
    });
    async move {
        let _ = wait.await;
    }
}

pub struct PendingTransfer<F: Format> {
    reply: ReplyFuture,
    returns: Option<Box<dyn FnOnce(Reply) -> DynImage<F> + Send>>,
}

impl<F: Format> PendingTransfer<F> {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new<C: FnOnce(Reply) -> DynImage<F> + Send + 'static>(
        reply: ReplyFuture,
        returns: C,
    ) -> Self {
        Self {
            reply,
            returns: Some(Box::new(returns)),
        }
    }
}

#[derive(Debug)]
pub struct ReplyFuture {
    ident: ActionIdent,
    action_number: Marker,
    /// The command whose answer this future resolves to, handed to the
    /// [`Reply`] so a refusal can name it.
    diagnostic: Diagnostic,
}

#[derive(Debug)]
enum ActionIdent {
    ImageNumber { number: usize },
    ImageId { id: Id },
}

impl ReplyFuture {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new(ident: ActionIdent, diagnostic: Diagnostic) -> Self {
        // TODO: fix this nonesense
        let marker = id::alloc() + 99999;

        // Register eagerly: the ack can arrive before the future is ever
        // polled (sync() may not run until much later). Without this the
        // router sees no pending marker and drops the ack on the floor.
        //
        // if router calls on noop waker before the future is awaited the wake is ignored,
        // however the first poll on the future (from .await) will resolve to the ready
        R.write().pending.insert(marker, Waker::noop().clone());

        // TODO: Probably move inside the .send
        // Send marker as well, marking everything received before that to this action.
        Message::new()
            .cd('a', 'q')
            .cd('i', marker)
            .cd('f', 24)
            .cd('s', 1)
            .cd('v', 1)
            .payload("AAAA")
            .send_raw(false);

        ReplyFuture {
            ident,
            action_number: marker,
            diagnostic,
        }
    }
}

impl<F: Format> Drop for PendingTransfer<F> {
    /// Take down an image nobody claimed.
    ///
    /// A transfer that resolved handed its image to its waiter and took `returns`, so there
    /// is nothing left here; one dropped before its answer has left a transmit on the
    /// terminal that no caller can name any more. The transfer is what names it, so the wait
    /// for the answer happens here — and only briefly: a terminal that has not answered
    /// within [`DROP_WAIT`] is one whose answer is not on its way to this drop, and the
    /// frame behind it is more valuable than the cleanup. Past the wait the picture is left
    /// where it is and the session carries on.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        let Some(returns) = self.returns.take() else {
            return;
        };
        // The reply router is a thread of its own, so blocking here still gets the answer:
        // the executor wakes this thread and the router delivers.
        let reply = std::pin::pin!(poll_fn(|cx| Pin::new(&mut self.reply).poll(cx)));
        let deadline = std::pin::pin!(after(DROP_WAIT));
        match futures::executor::block_on(futures::future::select(reply, deadline)) {
            // The image's `delete` is what takes the picture down.
            futures::future::Either::Left((reply, _)) => match Res::<Reply>::from(reply) {
                Ok(reply) => {
                    let image = returns(reply);
                    image.delete();
                }
                Err(e) => tracing::warn!("easytgp: a dropped transmit failed: {e}"),
            },
            futures::future::Either::Right(_) => {
                tracing::debug!("easytgp: a dropped transmit was not answered in time; left as is")
            }
        }
    }
}

impl<F: Unpin + Format> Future for PendingTransfer<F> {
    type Output = Res<DynImage<F>>;

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let s = self.get_mut(); // TODO: Should be zero-copy, but worth to verify

        std::pin::Pin::new(&mut s.reply)
            .poll(cx)
            .map(Into::<Res<Reply>>::into)
            .map_ok(|r| s.returns.take().unwrap()(r))
    }
}

impl Future for ReplyFuture {
    type Output = Reply;

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let s = self.get_mut();
        let mut r = R.write();

        if let Some(reply) = r.ready.remove(&s.action_number) {
            return std::task::Poll::Ready(Reply {
                message: reply,
                diagnostic: s.diagnostic.clone(),
            });
        }
        r.pending.insert(s.action_number, cx.waker().clone());

        std::task::Poll::Pending
    }
}

/// Take this terminal out of its line discipline, so replies can be read at all.
///
/// The reply router reads the terminal's answers off the caller's stdin, and the
/// line discipline decides when those bytes arrive. With `ICANON` on, input is held
/// until a newline — and a graphics reply has no newline, so the router never sees
/// one and every transmit waits forever. With `ECHO` on, whatever is typed comes
/// back into the stream being parsed.
///
/// Called by [`Controller::init_with_sink`], so no caller has to know that a
/// graphics library needs raw mode. A caller that wants its modes restored still
/// has to do that itself: this is a plug, not a guard.
///
/// Not a failure when there is no terminal. A pipe, a pty with no discipline, or a
/// test running with stdin from `/dev/null` are all legitimate, and they have no
/// modes to set — which is why nothing here is `unwrap`ped or returned. The version
/// of this that lived in a global initializer aborted the process on exactly those
/// cases.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn take_terminal_raw() {
    let stdin = std::io::stdin();
    let Ok(mut modes) = rustix::termios::tcgetattr(&stdin) else {
        // Not a terminal, so there is no line discipline to turn off.
        return;
    };
    modes.make_raw();
    if let Err(e) =
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &modes)
    {
        log_reply_error(&format!(
            "could not take the terminal out of line mode: {e}"
        ));
    }
}

pub struct Controller {
    router_handle: JoinHandle<()>,
    num_alloc: Slab<ImgNumber>,
}

impl Controller {
    /// Read the terminal's replies off `stdin`, writing escapes to stdout.
    ///
    /// The path for a caller that owns the terminal outright: the renderer is the
    /// only writer, so there is nothing to share and nothing to strip out of the
    /// input.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn init(stdin: impl std::io::Read + Send + 'static) -> Arc<Controller> {
        Self::start(stdin, std::io::sink())
    }

    /// [`Controller::init`], that also hands back the input the replies are mixed with.
    ///
    /// A terminal's answers and the user's keystrokes arrive on one descriptor, and
    /// only this library can tell them apart. A wrapper that owns that descriptor
    /// therefore hands it here and gets the input back on `forward`: everything that
    /// is not one of our replies, in order, with nothing else changed.
    ///
    /// So the ordinary path is this path with `io::sink()` for `forward`, which is
    /// what [`Controller::init`] is.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn init_with_forwarding(
        stdin: impl std::io::Read + Send + 'static,
        forward: impl std::io::Write + Send + 'static,
    ) -> Arc<Controller> {
        Self::start(stdin, forward)
    }

    /// Read this terminal in, splitting off the keyboard the command should see.
    ///
    /// A terminal's input is two streams that arrived on one descriptor: this library's own
    /// replies to the escapes it wrote, and everything else, which is the user typing. Only this
    /// side can tell them apart, so it is this side that splits them — once, here, rather than in
    /// every caller.
    ///
    /// `input` is every byte that was not a reply, in order, unchanged, and it is left blocking:
    /// its reader forwards it to the command's stdin and has nothing else to do while it waits.
    ///
    /// Escapes go to this process's stdout, written and flushed on the calling thread. No sink, no
    /// pipe, no queue: a transfer that is awaited has to be on the wire before the wait starts, or
    /// the terminal is never asked and the wait can only time out.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn init_with_pipe(
        stdin: impl std::io::Read + Send + 'static,
    ) -> std::io::Result<(Arc<Controller>, std::io::PipeReader)> {
        let (input, writing_input) = std::io::pipe()?;
        let controller = Self::start(stdin, writing_input);
        Ok((controller, input))
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn start(
        stdin: impl std::io::Read + Send + 'static,
        forward: impl std::io::Write + Send + 'static,
    ) -> Arc<Controller> {
        // The router is about to read replies off this terminal, which it cannot do
        // while the line discipline is holding them.
        take_terminal_raw();
        Arc::new(Controller {
            router_handle: ReplyRouter::start_forwarding(stdin, forward),
            num_alloc: {
                let mut slab = Slab::new();
                slab.next();
                slab
            },
        })
    }

    /// Takes image::RgbaImage or image::RgbImage
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new_png(
        &self,
        image: image::ImageBuffer<impl AnyFormat, Vec<u8>>,
    ) -> Res<ImageRequest<Png>> {
        // TODO: allocate with the correct capacity.
        let mut bytes = vec![];
        image.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)?;
        Ok(self.new_from_raw(Png, bytes, None))
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new_rgb(&self, image: image::RgbImage, size: ImageSize) -> ImageRequest<Rgb> {
        self.new_from_raw(Rgb, image.into_vec(), Some(size))
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new_rgba(&self, image: image::RgbaImage, size: ImageSize) -> ImageRequest<Rgba> {
        self.new_from_raw(Rgba, image.into_vec(), Some(size))
    }

    /// Create an image request from raw parts.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new_from_raw<F: Format>(
        &self,
        format: F,
        bytes: Vec<u8>,
        size: Option<ImageSize>,
    ) -> ImageRequest<F> {
        ImageRequest {
            format,
            data: base64_turbo::STANDARD.encode(bytes).into_bytes(),
            size,
            shm: None,
        }
    }

    /// Stage packed RGB pixels in a shared memory object and return a request
    /// that transmits them with the `t=s` medium.
    ///
    /// The object is filled once and the wire command carries only its name, so
    /// no image bytes are base64-encoded or compressed. Compare
    /// [`Controller::new_rgb`], which encodes and inlines every pixel.
    ///
    /// Only use this when the terminal shares this machine's memory: across a
    /// network the object is on the wrong side of the connection. The terminal
    /// is expected to unlink the object once it has read it; the frame is held
    /// by the request until then.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new_shm_rgb(&self, image: image::RgbImage) -> Res<ImageRequest<Shm>> {
        let size = ImageSize {
            width: image.width(),
            height: image.height(),
        };
        // The image buffer moves into the object rather than being copied: at
        // frame sizes a copy here is several megabytes of memcpy per frame.
        let frame = Arc::new(ShmFrame::create_owned(image.into_vec())?);
        Ok(ImageRequest {
            format: Shm,
            // The payload for this medium is the object's name, not pixels.
            data: frame.payload(),
            size: Some(size),
            shm: Some(frame),
        })
    }

    // TODO: route errors here.
    // The only way for the user to run action directly is through this
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn raw_action(&self) -> Message {
        Message::new()
    }
}

impl PlacementHandle {
    /// Deletes the existing placement and returns a new one instead.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn replace(self, _request: PlacementRequest) -> Self {
        todo!()
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn delete(self) {
        todo!()
    }
}

// controller creates and image
// image can place itself and preserve the placements
// pla
//
// vs
//
// ImageRequest -> ImageHandle;
//
// PlaceRequest -> PlacementHandle;
//
// can drop the image request or the placement request handles. They are linked in the double linked list.
//
// fh.edit();
//
//
//
//

// impl Renewable for Placement {
//     fn renew(self, c: &mut Controller) -> Self {}
// }

pub type Res<R> = Result<R, TGPError>;

/// A command as a failure reports it: its control data, and how large its payload was.
///
/// The payload's bytes are dropped rather than carried: they are base64 of pixel data
/// or an object name, so printing them says nothing about what was asked for and can
/// be megabytes long. Its size is kept, because a refusal of a two-megabyte transmit
/// is a different report from a refusal of a placement.
#[derive(Debug, Clone)]
pub struct Diagnostic(Message, Option<usize>);

impl Diagnostic {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn of(command: &Message) -> Self {
        Self(
            Message {
                cds: command.cds.clone(),
                payload: None,
            },
            command.payload.as_ref().map(Vec::len),
        )
    }
}

impl Display for Diagnostic {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.1 {
            Some(len) => write!(f, "{} with {len} bytes of payload", self.0),
            None => write!(f, "{}", self.0),
        }
    }
}
pub type Id = u32;
pub type ImgNumber = u32;
pub type FrameIdx = usize;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DynImageHandle {
    id: DynId,
}

// /// Optional store for the images. Can be used as a central registry for all images
// pub struct ImageStore {
//     images: HashMap<DynImageHandle, DynImage>,
// }

// impl ImageStore {
//     pub fn store(&mut self, image: DynImage) -> DynImageHandle {
//         let h = DynImageHandle {
//             id: image.id.clone(),
//         };
//         self.images.insert(h.clone(), image);
//         h
//     }

//     pub fn get(&mut self, handle: &DynImageHandle) -> Option<&mut DynImage> {
//         self.images.get_mut(handle)
//     }
// }

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct PlacementHandle {
    id: DynId,
    request: Arc<PlacementRequest>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FrameHandle {
    base_image: Id,
    index: usize,
    // request: Arc<NewFrameRequest>,
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
enum DynId {
    Assigned(Arc<Id>),
    Waiting(),
}

impl DynId {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new(id: Id) -> Self {
        Self::Assigned(Arc::new(id))
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn assigned(&self) -> Id {
        match self {
            DynId::Assigned(rw_lock) => **rw_lock,
            DynId::Waiting() => todo!(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ImageRequest<F: Format> {
    format: F,
    size: Option<ImageSize>,
    // Encoded in base64
    data: Vec<u8>,
    /// The shared memory object backing `data` when the medium is `t=s`.
    ///
    /// Held here rather than in the caller so it lives exactly as long as the
    /// image does: the terminal reads it when it parses the escapes, and the
    /// protocol has the terminal unlink what it reads.
    shm: Option<Arc<ShmFrame>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

/// The `s`/`v` a frame command must carry, given whatever the caller supplied.
///
/// A frame with a raw format is sized from these values by the terminal, which
/// computes the payload length as `width * height * bytes_per_pixel` and rejects
/// a zero-sized frame outright. An explicit request wins; otherwise the image
/// knows its own size, and falling back to it is what makes a caller that passes
/// `..Default::default()` work.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn resolve_dims(
    requested: Option<u32>,
    requested_other: Option<u32>,
    image: Option<ImageSize>,
) -> (Option<u32>, Option<u32>) {
    (
        requested.or(image.map(|s| s.width)),
        requested_other.or(image.map(|s| s.height)),
    )
}

// #[derive(Clone, Copy, Debug, Default)]
// pub enum Format {
//     #[default]
//     RGB,
//     RGBA,
//     PNG,
// }

// impl From<Format> for ControlData {
//     fn from(value: Format) -> Self {
//         ControlData(
//             "f",
//             match value {
//                 Format::RGB => 24,
//                 Format::RGBA => 32,
//                 Format::PNG => 100,
//             }
//             .to_string(),
//         )
//     }
// }

/// The pixel format a frame is transmitted in.
///
/// Public so a caller can be generic over the medium: the choice of [`Png`] or
/// [`Shm`] is the caller's, and a caller that wants one function for either cannot
/// name the bound otherwise.
///
/// `Unpin` is part of the contract rather than a bound the caller adds, because a
/// transmission is a `Future` and awaiting one needs it: a format that could not be
/// sent would be a format that implements this trait and nothing else.
/// A medium an image can be sent in.
///
/// `Send` because a session that owns a request for one is a task of its own: every attached
/// client runs beside the others, so a request that could not cross a thread would pin a client
/// to whichever thread dialed it.
pub trait Format: Copy + Clone + Default + Unpin + Send + 'static {
    fn to_cd(self) -> ControlData;

    /// Build a request for this medium from decoded pixels.
    ///
    /// The constructor for the medium, named so that a caller generic over [`Format`]
    /// can build a request without branching on the type. Without it, a caller that
    /// wants one piece of code for either medium has to choose between
    /// [`Controller::new_png`] and [`Controller::new_shm_rgb`] at every frame, which
    /// is the branch the type parameter exists to remove.
    ///
    /// Required rather than defaulted: a new medium has to say how pixels reach the
    /// terminal, and a default would silently pick one of the two.
    fn request(controller: &Controller, pixels: RgbImage) -> Res<ImageRequest<Self>>;

    /// The wire byte for the protocol's `t` key: the transmission medium.
    ///
    /// Direct sends the pixel data inline in the escape. Shared memory (`s`)
    /// sends only an object *name*, and the terminal maps the pixels out of it.
    /// A parser that does not recognize a value treats it as direct.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn medium(self) -> &'static str {
        "d"
    }

    /// Whether `data` is payload bytes rather than an object name.
    ///
    /// Chunking only makes sense for inline payloads; a local medium is a single
    /// command naming an object, so it must never be split across `m=1` chunks.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn is_inline(self) -> bool {
        true
    }

    /// Whether a transmitted frame must state its pixel dimensions.
    ///
    /// The terminal sizes a raw frame's payload as
    /// `width * height * bytes_per_pixel`, and reports "Zero width/height not
    /// allowed" when those are absent. PNG instead carries its own size in its
    /// header, so declaring one is pointless there — and actively harmful: the
    /// declared size is still checked against the image, so a stale value would
    /// be rejected where omitting it was fine.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn needs_dimensions(self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Default)]
pub struct Png;
impl Format for Png {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn to_cd(self) -> ControlData {
        ControlData('f', 100.to_string())
    }
    /// A PNG describes its own dimensions, so none are declared.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn needs_dimensions(self) -> bool {
        false
    }
    /// Encoded here, then carried inline: the pixels are in the escape itself.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn request(controller: &Controller, pixels: RgbImage) -> Res<ImageRequest<Self>> {
        controller.new_png(pixels)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Rgb;
impl Format for Rgb {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn to_cd(self) -> ControlData {
        ControlData('f', 24.to_string())
    }
    /// Raw pixels have to be declared with the image's own size.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn request(controller: &Controller, pixels: RgbImage) -> Res<ImageRequest<Self>> {
        let size = ImageSize {
            width: pixels.width(),
            height: pixels.height(),
        };
        Ok(controller.new_rgb(pixels, size))
    }
}

#[derive(Clone, Copy, Default)]
pub struct Rgba;
impl Format for Rgba {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn to_cd(self) -> ControlData {
        ControlData('f', 32.to_string())
    }
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn request(controller: &Controller, pixels: RgbImage) -> Res<ImageRequest<Self>> {
        // The alpha channel is not in the caller's buffer, so it is added opaque:
        // `new_rgba` takes RGBA and every pixel here is fully opaque.
        let width = pixels.width();
        let height = pixels.height();
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for pixel in pixels.pixels() {
            rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 0xff]);
        }
        let image = image::RgbaImage::from_raw(width, height, rgba)
            .expect("the buffer is exactly width * height * 4 by construction");
        Ok(controller.new_rgba(image, ImageSize { width, height }))
    }
}

/// RGB pixels delivered through a POSIX shared memory object (`t=s`).
///
/// The payload is the base64 of the object's *name*, not of the pixels: the
/// terminal opens the name, maps it, reads, and then unlinks it. That is the
/// point of the medium — no base64 of the image and no compression, so a frame
/// costs one pass over the pixels instead of two passes and a third more bytes.
///
/// Only meaningful when the terminal is on this machine; across a network the
/// object would be on the wrong side of the connection.
#[derive(Clone, Copy, Default)]
pub struct Shm;
impl Format for Shm {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn to_cd(self) -> ControlData {
        ControlData('f', 24.to_string())
    }
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn medium(self) -> &'static str {
        "s"
    }
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn is_inline(self) -> bool {
        false
    }
    /// Staged in a shared memory object: the escape carries the object's name, and
    /// the terminal maps it rather than decoding anything.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn request(controller: &Controller, pixels: RgbImage) -> Res<ImageRequest<Self>> {
        controller.new_shm_rgb(pixels)
    }
}

/// A POSIX shared memory object holding one image's pixels.
///
/// On Linux a POSIX shared memory object *is* a file under `/dev/shm`:
/// `shm_open("/name", …)` is `open("/dev/shm/name", …)`. Plain file I/O at that
/// path therefore produces an object the terminal's own `shm_open` resolves,
/// which avoids needing a libc binding here for a single syscall.
///
/// *Lifetime:* the specification makes the terminal responsible for unlinking
/// an object once it has read it, so this must outlive the transmit call and
/// must not unlink eagerly — racing the emulator to the name loses silently,
/// because the replies that would report it are suppressed. [`Drop`] removes
/// any name still present, which covers both a terminal that never read it and
/// a process that is going away.
pub struct ShmFrame {
    /// The name as the protocol wants it: a leading `/`, no other `/`.
    name: String,
    path: std::path::PathBuf,
    /// The pixels the object was filled from.
    ///
    /// The terminal unlinks the object once it has read it, so the name is only
    /// usable until the command is processed and cannot be re-sent. Keeping the
    /// bytes is what makes a second transmission possible, and it costs nothing
    /// extra: the caller's own copy is dropped after this, so the data moves
    /// here rather than being duplicated.
    data: Vec<u8>,
}

impl ShmFrame {
    /// The bytes this object was filled with.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Create an object from bytes the caller no longer needs.
    ///
    /// The owned form exists so the hot path does not copy a frame twice: with
    /// [`ShmFrame::create`] the caller's `Vec` becomes a slice and is cloned into
    /// the object, which for a full frame is several megabytes of memcpy.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn create_owned(data: Vec<u8>) -> Res<Self> {
        Self::build(data)
    }

    /// Create an object of `len` bytes and fill it with `data`.
    ///
    /// Fails on a platform with no `/dev/shm`, or when the name is already
    /// taken (a stale object from a dead process whose pid was reused).
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn create(data: &[u8]) -> Res<Self> {
        Self::build(data.to_vec())
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn build(data: Vec<u8>) -> Res<Self> {
        let dir = std::path::Path::new(SHM_DIR);
        if !dir.is_dir() {
            return Err(TGPError::Shm(format!(
                "{SHM_DIR} is not available; the shared memory medium needs a POSIX shm filesystem"
            )));
        }
        // Names must fit the platform's limit (macOS caps them at 31 bytes
        // including the slash) and must contain no `/` after the first.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("/easytgp{:x}-{:x}", std::process::id(), serial);
        let path = dir.join(name.trim_start_matches('/'));

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| TGPError::Shm(format!("creating {}: {e}", path.display())))?;
        file.set_len(data.len() as u64)
            .and_then(|()| {
                use std::io::{Seek as _, Write as _};
                file.rewind()?;
                file.write_all(&data)
            })
            .map_err(|e| {
                // Never leave a partial object behind under a fresh name.
                let _ = std::fs::remove_file(&path);
                TGPError::Shm(format!("writing {}: {e}", path.display()))
            })?;
        Ok(Self { name, path, data })
    }

    /// Create a fresh object holding the same bytes.
    ///
    /// The previous object is gone by now: the terminal unlinks what it reads,
    /// so a re-send has to name a new one. The bytes are already here, so this
    /// is one write and no pixel work.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn recreate(&self) -> Res<Self> {
        Self::create(&self.data)
    }

    /// The object's name, as the `t=s` payload is base64 of.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Re-transmit this frame as a fresh object with the same bytes.
    ///
    /// For putting an image back after a terminal discarded it: a whole-screen
    /// erase frees the terminal's *copy* of the image, and its own unlink has
    /// already removed ours, so a new object is needed. The bytes are already
    /// here, so this costs one write and no pixel work, where re-encoding from
    /// the caller's frame would cost a full frame of memcpy.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn resend(&self, size: ImageSize) -> Res<ImageRequest<Shm>> {
        let frame = Arc::new(self.recreate()?);
        Ok(ImageRequest {
            format: Shm,
            data: frame.payload(),
            size: Some(size),
            shm: Some(frame),
        })
    }

    /// The base64 payload this medium carries in place of pixel data.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn payload(&self) -> Vec<u8> {
        base64_turbo::STANDARD
            .encode(self.name.as_bytes())
            .into_bytes()
    }
}

impl std::fmt::Debug for ShmFrame {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShmFrame")
            .field("name", &self.name)
            .finish()
    }
}

impl Drop for ShmFrame {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        // The terminal normally got there first, in which case this is a no-op.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Where Linux keeps POSIX shared memory objects.
const SHM_DIR: &str = "/dev/shm";

pub trait AnyFormat: image::Pixel<Subpixel = u8> + image::PixelWithColorType {}
impl AnyFormat for image::Rgb<u8> {}
impl AnyFormat for image::Rgba<u8> {}

impl<F: Format + 'static> ImageRequest<F> {
    // pub fn transplace(self, placement: PlacementRequest) -> DynImageHandle {
    //     let payload = base64_turbo::STANDARD.encode(self.data.as_slice());
    //     let a = Action::new()
    //         .cd("a", "T")
    //         .push_cd(self.format.into())
    //         .payload(payload);

    //     placement.add_cds(a).commit();
    //     // AnonymousImage { request: self }
    //     todo!()
    // }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn transmit(self) -> PendingTransfer<F> {
        let id = DynId::new(id::alloc());

        PendingTransfer::new(self.exec_transmit('I', id.assigned()), |r| {
            // The id comes from the terminal, so this is the only place that
            // learns it. A missing one used to panic, which took the whole
            // process down over a reply this layer failed to interpret. `DynId`
            // has no "unknown" state and `PendingTransfer` is a `Future` whose
            // `Output` is an image, so there is no `Err` to return: id 0 is
            // reported instead, which names no image and so draws nothing rather
            // than drawing the wrong thing.
            let id: u32 = r
                .message
                .as_ref()
                .and_then(|m| m.get_from_key('i'))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if id == 0 {
                log_reply_error("transmit: the terminal's reply carried no image id");
            }

            DynImage {
                id: DynId::Assigned(Arc::new(id)),
                request: self,
                placements: HashSet::new(),
                frames: HashMap::new(),
                pl_id_alloc: {
                    let mut slab = Slab::new();
                    slab.next();
                    slab
                },
                held: None,
                frame_shm: vec![],
                pending: vec![],
            }
        })
    }

    /// Transmit under an id that already exists, replacing its data.
    ///
    /// Named with `i=`, the image *id*. `I=` is the image *number*, which is a
    /// different namespace: the terminal answers a numbered transmit by creating
    /// a brand-new image and reporting its id, so re-sending under `I=` would
    /// leave the original pixels untouched and leak one image per frame until
    /// the storage quota evicted them.
    ///
    /// For a stream where the terminal may discard the image at any time: a
    /// fresh id each frame would invalidate every placeholder cell referencing
    /// the old one, because the id lives in the cell's color. Reusing the id
    /// means a re-send can be unconditional and the client never repaints.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn transmit_as(self, id: Id) -> PendingTransfer<F> {
        // Moved into the closure rather than captured by reference: the closure
        // is boxed as `'static`, since the reply may arrive much later.
        PendingTransfer::new(self.exec_transmit('i', id), move |_r| DynImage {
            id: DynId::Assigned(Arc::new(id)),
            request: self,
            placements: HashSet::new(),
            frames: HashMap::new(),
            pl_id_alloc: {
                let mut slab = Slab::new();
                slab.next();
                slab
            },
            held: None,
            frame_shm: vec![],
            pending: vec![],
        })
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn exec_transmit(&self, key: char, id: Id) -> ReplyFuture {
        // The `t` key must precede the payload: for a shared memory medium the
        // payload is an object name, not pixels.
        let medium = self.format.medium();
        let inline = self.format.is_inline();
        Message::new()
            .cd(key, id)
            .cd_opt('s', self.size.map(|s| s.width))
            .cd_opt('v', self.size.map(|s| s.height))
            .push_cd(self.format.to_cd())
            .cd('t', medium)
            // TODO: I don't like clone here
            .payload(self.data.clone())
            .send_medium(inline)
    }

    // TEMPORARY API. Remove once `transplace` does this itself.
    /// Put this request's pixels back into a shared memory object it can name again.
    ///
    /// A terminal unlinks a shared memory object once it has read it, so a request kept past
    /// its transmit carries a name that no longer resolves and the terminal answers `EINVAL`.
    /// The bytes are still here, so a fresh object is what makes the name mean something.
    ///
    /// Only the shared memory medium has an object; an inline one carries its pixels in the
    /// payload and needs nothing.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn temp_remove_this_api_maybe_resend_shm(mut self) -> Res<Self> {
        if let Some(held) = self.shm.take() {
            let frame = Arc::new(held.recreate()?);
            self.data = frame.payload();
            self.shm = Some(frame);
        }
        Ok(self)
    }

    /// Transmit under an existing id *and* place it, in one command (`a=T`).
    ///
    /// This exists because [`ImageRequest::transmit_as`] followed by
    /// [`DynImage::place`] is two commands, and the terminal **deletes an image's
    /// placements when its data is replaced**. Between the two, the image is on screen
    /// with nothing drawing it, and that gap is a round trip wide — visible as a
    /// flicker on every frame of a stream. One command leaves no gap to see.
    ///
    /// `p=` names the placement it makes, so a later frame replaces that placement
    /// rather than adding another. Without it the terminal treats each command as a
    /// request for a *new* placement, which is a leak: one more every frame.
    ///
    /// Both halves of the geometry travel together and do not collide: `s`/`v` are the
    /// transmitted data's size, `c`/`r` are the cell box the image is fitted into.
    ///
    /// The returned image holds the placement handle, so [`DynImage::displace`] and
    /// [`DynImage::delete`] see it — the placement was made by a command that also
    /// carried pixels, but it is an ordinary placement afterwards.
    #[cfg_attr(
        feature = "tracy",
        tracing::instrument(name = "tgp.transplace", skip_all)
    )]
    pub fn transplace(self, id: Id, placement: PlacementRequest) -> PendingTransfer<F> {
        let placement_id = placement.placement_id.unwrap_or_else(id::alloc);
        let reply = self.exec_transplace(id, &placement, placement_id);
        let placement = PlacementRequest {
            placement_id: Some(placement_id),
            ..placement
        };
        // Moved into the closure rather than captured by reference: the closure is
        // boxed as `'static`, since the reply may arrive much later.
        PendingTransfer::new(reply, move |_r| DynImage {
            id: DynId::Assigned(Arc::new(id)),
            placements: HashSet::from([PlacementHandle {
                id: DynId::new(placement_id),
                request: Arc::new(placement),
            }]),
            request: self,
            frames: HashMap::new(),
            pl_id_alloc: {
                let mut slab = Slab::new();
                slab.next();
                slab
            },
            held: None,
            frame_shm: vec![],
            pending: vec![],
        })
    }

    /// The one command that both replaces an image's pixels and pins its placement.
    ///
    /// The keys are [`ImageRequest::exec_transmit`]'s and [`PlacementRequest::exec_place`]'s
    /// together, with `a=T` in place of the transmit's implicit add: `T` is the
    /// protocol's "transmit and place", and it is the only action that does both.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn exec_transplace(
        &self,
        image_id: Id,
        placement: &PlacementRequest,
        placement_id: Id,
    ) -> ReplyFuture {
        let medium = self.format.medium();
        let inline = self.format.is_inline();
        let request = Message::new()
            .cd('a', "T")
            .cd('i', image_id)
            .cd('p', placement_id)
            // The transmitted data's size. Not the same keys as the cell box below.
            .cd_opt('s', self.size.map(|s| s.width))
            .cd_opt('v', self.size.map(|s| s.height))
            .push_cd(self.format.to_cd())
            .cd('t', medium)
            // The placement: where the image goes, and in what box.
            .cd_opt('c', placement.cols)
            .cd_opt('r', placement.rows)
            .cd_opt('X', placement.offset_x)
            .cd_opt('Y', placement.offset_y)
            .cd_opt('x', placement.x)
            .cd_opt('y', placement.y)
            .cd_opt('z', placement.z)
            .cd_opt('w', placement.width)
            .cd_opt('h', placement.height)
            // Without this the terminal moves the cursor once per placement, by the
            // placement's own box: on a stream that is a scroll per frame.
            .cd_if(placement.fix_cursor, 'C', 1)
            // A virtual placement is a prototype the client's placeholder cells resolve
            // against, so the image is anchored to text rather than to where the cursor
            // happened to be. Transmitting into one is allowed, and is the whole point
            // of this action here.
            .cd_if(placement.virtual_placement, 'U', 1)
            // TODO: I don't like clone here
            .payload(self.data.clone());

        // The move goes out with the placement it positions, and the cursor is put back after:
        // the other writer on this terminal tracks the cursor itself and moves it only when it
        // believes it has moved, so a placement that left it moved makes that writer's next cells
        // land here.
        match placement.at {
            Some((row, col)) => {
                let aident = request.ident();
                let diagnostic = Diagnostic::of(&request);
                writer::send(around_cursor(row, col, &request.into_escape()));
                ReplyFuture::new(aident, diagnostic)
            }
            None => request.send_medium(inline),
        }
    }
}

pub struct DynImage<F: Format> {
    id: DynId,
    // Remember what placements are attached to this image.
    placements: HashSet<PlacementHandle>,
    frames: HashMap<FrameHandle, FrameIdx>,
    /// The request that can send these pixels again.
    ///
    /// Moved into a value that drops, never out of the image: this type has a `Drop`, and
    /// Rust forbids moving a field out of one. `dispose` is what takes the image apart.
    request: ImageRequest<F>,
    /// Shared memory objects backing frames that have been sent but not yet
    /// acknowledged.
    ///
    /// A frame transmission carries the object's *name*, and the terminal reads
    /// the object after it has parsed that command. Holding the request here for
    /// the first frame is not enough: every later frame is created from a fresh
    /// request, which would be dropped at the end of `new_frame`/`edit_frame`
    /// and unlink the object before the terminal ever opened it. Keeping the
    /// object alive until the reply arrives is what makes the medium usable for
    /// animation rather than only for a single image.
    frame_shm: Vec<Arc<ShmFrame>>,
    /// The object backing the most recently sent frame, kept after its reply
    /// lands.
    ///
    /// A terminal frees its own copy of the image on a whole-screen erase, and
    /// the object here is the only remaining copy of those pixels: the caller
    /// streams and does not repeat a frame. Holding it lets the image be sent
    /// again without re-encoding, which is the difference between one command
    /// and a full frame of memcpy per restore. See [`DynImage::last_object`].
    held: Option<Arc<ShmFrame>>,
    pl_id_alloc: Slab<Id>,
    pending: Vec<ReplyFuture>,
}

pub struct SyncData {
    /// How long the
    took: Duration,
}

#[derive(Debug)]
pub struct PendingSync<'a> {
    pending: &'a mut Vec<ReplyFuture>,
    /// Objects backing frames already sent.
    ///
    /// Released only once every pending op has been acknowledged: the reply is
    /// the terminal telling us it processed the command, and it reads the object
    /// while processing. Dropping one earlier would unlink it before the
    /// terminal opened it, which is the failure this whole lifetime exists to
    /// avoid.
    frame_shm: &'a mut Vec<Arc<ShmFrame>>,
    /// Where the last object goes instead of being dropped, so the image can be
    /// sent again after a terminal erases it.
    held: &'a mut Option<Arc<ShmFrame>>,
}

impl<'a> Future for PendingSync<'a> {
    type Output = Res<()>;

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        use std::task::Poll::*;
        let mut i = 0;
        let mut still_pending = false;
        while i < self.pending.len() {
            match pin!(&mut self.pending[i]).poll(cx) {
                Ready(r) => {
                    if let Err(e) = Into::into(r) {
                        return Ready(Err(e));
                    }
                    self.pending.swap_remove(i); // resolved → remove; don't bump i
                }
                Pending => {
                    // Still in flight: the inner future has registered our
                    // waker, so the router will re-poll us when it's done.
                    // Remember and keep it.
                    still_pending = true;
                    i += 1;
                }
            }
        }
        // True backpressure: only resolve once every op has been acked.
        // Otherwise we produce frames faster than the terminal can apply
        // them and the pipe floods.
        if still_pending {
            Pending
        } else {
            // Every op is acknowledged, so every object has been read. Releasing
            // them here is what keeps a long animation from accumulating a full
            // frame's pixels per frame.
            //
            // The newest one is kept: a terminal frees its own copy of the image
            // on a whole-screen erase, and this object is then the only copy of
            // those pixels left, since the caller streams and does not repeat a
            // frame. The vector is newest-first because frames are pushed in
            // order, so the last element was sent most recently.
            if let Some(last) = self.frame_shm.pop() {
                *self.held = Some(last);
            }
            self.frame_shm.clear();
            Ready(Ok(()))
        }
    }
}

impl<F: Format> Drop for DynImage<F> {
    /// Take the picture off the terminal when nothing claims it any more.
    ///
    /// The terminal holds an image until it is told otherwise, and the image's id is the only
    /// name the delete can use. Every path that hands the picture on goes through `dispose`,
    /// which never runs this; what lands here is an image that was simply let go.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        self.delete_escape();
    }
}

impl<F: Format> DynImage<F> {
    /// The image's id on the wire.
    ///
    /// Needed by callers that must name the image in their own escapes, the
    /// main case being Unicode placeholders: the id is encoded in the
    /// placeholder cell's foreground color, so the client has to know it.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn id(&self) -> Id {
        self.id.assigned()
    }

    /// Wait until all pending operations related to the image are done and their status collected
    /// In cases of errors, the first one is being returned
    ///
    /// `#[instrument]` rather than a span the caller enters: the wait is the terminal's answer
    /// arriving, and a caller that wrapped it would be timing a future it did not write.
    #[cfg_attr(feature = "tracy", tracing::instrument(name = "tgp.sync", skip_all))]
    pub fn sync<'a>(&'a mut self) -> PendingSync<'a> {
        PendingSync {
            pending: &mut self.pending,
            frame_shm: &mut self.frame_shm,
            held: &mut self.held,
        }
    }

    /// The shared memory object backing the most recently displayed frame.
    ///
    /// Held past its reply so the frame can be transmitted again without
    /// re-encoding it, which is what a terminal needs after a whole-screen erase
    /// frees its own copy of the image.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn last_object(&self) -> Option<Arc<ShmFrame>> {
        self.held.clone()
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(name = "tgp.place", skip_all))]
    pub fn place(&mut self, request: PlacementRequest) -> PlacementHandle {
        let id = request.placement_id.unwrap_or_else(id::alloc);
        let (fut, handle) = request.place(self.id.assigned(), id, "p");
        self.placements.insert(PlacementHandle {
            id: handle.id.clone(),
            request: handle.request.clone(),
        });

        self.pending.push(fut);

        handle
    }

    /// Send this image's pixels again and place them, in one command.
    ///
    /// [`DynImage::place`] moves a picture the terminal is holding, and the terminal is
    /// entitled to have stopped holding it: an image whose placements have all gone, or a
    /// screen it cleared, leaves `a=p` answering `ENOENT`, and `ENOENT` on a placement is
    /// a dead end — there is nothing to move and the caller has already given up its
    /// pixels. They are still here, in the medium's own object or in the payload, which is
    /// why re-sending them is the whole answer. `a=T` is the one command that makes a
    /// picture and places it, so the pane is never briefly empty.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn retransplace(mut self, placement: PlacementRequest) -> Res<PendingTransfer<F>> {
        let id = self.id.assigned();

        // The most recent frame is newer than the image's own object, so it is the one worth
        // sending: same pixels, one write, no re-encode.
        if let Some(held) = self.held.take() {
            self.request.shm = Some(held);
        }

        // The picture is handed on: no delete, so the drop is the one thing that must not run.
        Ok(self
            .dispose()
            .temp_remove_this_api_maybe_resend_shm()?
            .transplace(id, placement))
    }

    /// Send the next frame's pixels from an image that already exists, under `id` and in
    /// `placement`, in one `a=T`.
    ///
    /// The difference from [`ImageRequest::transplace`] is on the way out: the image keeps
    /// its place on the terminal and is consumed without running its `Drop`, so no delete is
    /// sent between one frame and the next. That delete is the whole reason this exists —
    /// deleting and re-making the picture under the same id is a frame with nothing on
    /// screen, a flicker at whatever rate the stream runs.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn retransplace2(
        mut self,
        id: Id,
        placement: PlacementRequest,
        request: ImageRequest<F>,
    ) -> PendingTransfer<F> {
        // The new frame takes the old one's place; the picture itself stays up.
        self.request = request;
        // The picture is handed on: no delete, so the drop is the one thing that must not run.
        self.dispose().transplace(id, placement)
    }

    /// Let go of this image without taking its picture off the terminal.
    ///
    /// The `Drop` that would send the delete is the one thing a plain `drop` cannot avoid,
    /// so the image is taken apart field by field — each moved into a value that drops here —
    /// and the empty shell is forgotten. Nothing is leaked and no delete is sent, which is
    /// what a picture that is being re-sent, or replaced by the next one, needs.
    fn dispose(mut self) -> ImageRequest<F> {
        let request = std::mem::take(&mut self.request);
        let placements = std::mem::take(&mut self.placements);
        let frames = std::mem::take(&mut self.frames);
        let frame_shm = std::mem::take(&mut self.frame_shm);
        let held = self.held.take();
        let pending = std::mem::take(&mut self.pending);
        let pl_id_alloc = std::mem::take(&mut self.pl_id_alloc);
        let id = std::mem::replace(&mut self.id, DynId::Waiting());
        std::mem::forget(self);
        drop((
            placements,
            frames,
            frame_shm,
            held,
            pending,
            pl_id_alloc,
            id,
        ));
        request
    }

    // TODO:
    // pub fn replace(&mut self, handle: PlacementHandle) {}

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn displace(&mut self, handle: PlacementHandle) -> Res<PlacementRequest> {
        if self.placements.remove(&handle) {
            // ^ Drops the value, reducing reference counter to just one.
            // Now we can just safely unwrap making it zero-copy
            Ok(Arc::try_unwrap(handle.request).expect("reference counter to be at one"))
            // Note: because the handles provided to the user can't be cloned, nor user can request more
            // we can assume the counter is always at 2.
        } else {
            todo!()
        }
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn restore(&mut self) {}

    /// Free the image on the terminal, handing back the request that can make it again.
    ///
    /// The pixels are not lost with the image: they come back here, because a caller that
    /// hid a window may want the same picture later, and re-encoding a frame is the
    /// expensive way to get them.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn delete(self) -> ImageRequest<F> {
        self.delete_escape();
        self.dispose()
    }

    /// Say that the terminal should forget this image.
    fn delete_escape(&self) {
        Message::new()
            .cd('a', "d")
            .cd('d', "i")
            .cd('i', self.id.assigned())
            .send();
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn resolve_frame_selector(&self, selector: FrameSelector) -> usize {
        use FrameSelector::*;
        match selector {
            Last => self.frames.len() + 1,
            First => 1,
            ID(id) => id,
        }
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new_frame(&mut self, config: NewFrameRequest<F>) -> FrameHandle {
        let base_frame = config.from_frame;
        let idx = self.frames.len() + 2;
        // First frame: no base canvas (c=0/absent — the frame IS the content).
        // Later frames: compose on top of the last existing frame.
        let base_idx = if self.frames.is_empty() {
            0
        } else {
            self.resolve_frame_selector(base_frame)
        };
        // The object outlives this call: the terminal reads it after parsing the
        // command this creates, so the image keeps it until the reply lands.
        if let Some(frame) = config.image.shm.clone() {
            self.frame_shm.push(frame);
        }
        let (handle, fut) = config.create(self.id.assigned(), base_idx, idx);

        self.frames.insert(handle.clone(), idx);
        self.pending.push(fut);
        handle
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn edit_frame(
        &mut self,
        handle: &FrameHandle,
        edit: FrameEdit<ComposeFromSelector, Upload<F>>,
    ) {
        let Some(frame_idx) = self.frames.get(handle) else {
            todo!()
        };

        let (message, inline) = match edit {
            FrameEdit::Compose(ComposeFromSelector {
                from_frame,
                width,
                height,
                src,
                dst,
            }) => (
                Message::new()
                    // Use frame composing api
                    .cd('a', "c")
                    // image context
                    .cd('i', self.id.assigned())
                    // source frame (base canvas) — spec: c = base data
                    .cd('c', self.resolve_frame_selector(from_frame))
                    // destination frame being edited — spec: r = edited frame
                    .cd('r', frame_idx)
                    // size
                    .cd('w', width)
                    .cd('h', height)
                    // source location
                    .cd('X', src.0)
                    .cd('Y', src.1)
                    // destination location
                    .cd('x', dst.0)
                    .cd('y', dst.1),
                true,
            ),

            FrameEdit::Upload(Upload {
                x,
                y,
                width,
                height,
                image,
            }) => {
                // A raw upload is sized from `s`/`v` by the terminal, so fall
                // back to the image's own dimensions rather than sending none.
                // A self-describing format declares nothing.
                let upload_dims = if image.format.needs_dimensions() {
                    resolve_dims(width, height, image.size)
                } else {
                    (None, None)
                };
                // The object must outlive this call, exactly as in `new_frame`.
                if let Some(frame) = image.shm.clone() {
                    self.frame_shm.push(frame);
                }
                (
                    Message::new()
                        // use standard frame action api
                        .cd('a', "f")
                        .cd('i', self.id.assigned())
                        // "r" instead of "c" so it edits the frame instead of creating the new one
                        .cd('r', frame_idx)
                        // A raw upload is sized from these, so fall back to the
                        // image's own dimensions rather than sending none; a
                        // self-describing format declares nothing, as above.
                        .cd_opt('s', upload_dims.0)
                        .cd_opt('v', upload_dims.1)
                        .cd_opt('x', x)
                        .cd_opt('y', y)
                        .push_cd(image.format.to_cd())
                        // Same as a frame transmission: name the medium, and do not
                        // chunk a payload that is an object name.
                        .cd('t', image.format.medium())
                        .payload(image.data.as_slice()),
                    image.format.is_inline(),
                )
            }
        };

        let reply = message.send_medium(inline);

        self.pending.push(reply);
        // PendingTransfer::new(reply, |_| ())
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn display_last_frame(&mut self) {
        self.display_frame(FrameSelector::Last)
    }

    // TODO: Use selector, rename to just display
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn display_frame(&mut self, frame: FrameSelector) {
        let reply = Message::new()
            .cd('a', "a")
            .cd('i', self.id.assigned())
            .cd('c', self.resolve_frame_selector(frame))
            .send();

        self.pending.push(reply);
    }
}

// /// Simple image, can't be directly deleted, can't be animated. only supports restore.
// #[derive(Clone, Debug)]
// pub struct AnonymousImage {
//     data: ImageRequest,
//     place: PlacementRequest,
// }

/// Animation based on a single image
/// and with the single frame
///
/// all changes are placed on the overlay.
///
/// Updates are not atomics, but it doesn't create new frames.
// pub struct ThinStreamer<F: Format> {
//     img: DynImage<F>,
// }

// impl ThinStreamer {
//     // pub fn new(base: ImageRequest) -> Self {
//     //     // ThinStreamer {
//     //     //     animation: base.transmit().into(),
//     //     // }
//     // }

//     pub fn update(&mut self, edit: FrameEdit<ComposeFromPrevious, Upload>) {
//         self.img.edit_frame(todo!(), edit.into());
//     }
// }

// pub struct AtomicStreamer {
//     animation: Animation,
//     pending: bool,
// }

// impl AtomicStreamer {
//     pub fn update(&mut self, patch: NewImage, offset: (u32, u32)) {
//         if !self.pending {
//             // create new frame
//             self.animation.new_frame(NewFrame {
//                 base_frame: FrameSelector::Last,
//                 image: patch,
//                 width: None,
//                 height: None,
//                 x: Some(offset.0),
//                 y: Some(offset.1),
//             });

//             self.pending = true;
//         } else {
//             // Edit frame instead
//             self.animation
//                 .frame(FrameSelector::Last)
//                 .unwrap()
//                 .edit(FrameEdit::Upload {
//                     x: (),
//                     y: (),
//                     width: (),
//                     height: (),
//                     image: (),
//                 });
//         }
//     }

//     pub fn present(&mut self) {}
// }

#[derive(Default)]
pub struct NewFrameRequest<F: Format> {
    pub from_frame: FrameSelector,
    pub image: ImageRequest<F>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub x: Option<u32>,
    pub y: Option<u32>,
}

impl<F: Format> NewFrameRequest<F> {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn create(
        self,
        // image where the change is happning
        base_image: Id,

        // compose from the frame at the given index
        from_frame_idx: FrameIdx,

        // frame index that is given to the new frame
        new_frame_idx: FrameIdx,
    ) -> (FrameHandle, ReplyFuture) {
        // A raw frame is sized from these by the terminal, which computes the
        // payload length as `width * height * bytes_per_pixel` and rejects a
        // zero-sized one. A self-describing format declares nothing: the size is
        // still checked against the image, so a wrong value would be worse than
        // none at all.
        let (width, height) = if self.image.format.needs_dimensions() {
            resolve_dims(self.width, self.height, self.image.size)
        } else {
            (None, None)
        };
        let reply = Message::new()
            .cd('a', "f")
            .cd('i', base_image)
            .cd_if(from_frame_idx > 0, 'c', from_frame_idx)
            .cd_opt('s', width)
            .cd_opt('v', height)
            .cd_opt('x', self.x)
            .cd_opt('y', self.y)
            .push_cd(self.image.format.to_cd())
            // The medium must be named on a frame transmission too, or an
            // object name would be read as inline pixel data.
            .cd('t', self.image.format.medium())
            .payload(self.image.data)
            .send_medium(self.image.format.is_inline());

        (
            FrameHandle {
                base_image,
                index: new_frame_idx,
            },
            reply,
        )
    }
}

#[derive(Clone, Copy, Default)]
pub enum FrameSelector {
    #[default]
    Last,
    First,
    ID(usize),
    // TODO?: Previous
}

impl FrameHandle {}

pub enum FrameEdit<C, U> {
    Compose(C),
    Upload(U),
}

pub struct ComposeFromSelector {
    from_frame: FrameSelector,
    // TODO: Make optionals
    width: u32,
    height: u32,
    src: (u32, u32),
    dst: (u32, u32),
}

pub struct ComposeFromPrevious {
    width: u32,
    height: u32,
    src: (u32, u32),
    dst: (u32, u32),
}

pub struct Upload<F: Format> {
    pub x: Option<u32>,
    pub y: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub image: ImageRequest<F>,
}

// impl<U> From<FrameEdit<ComposeFromPrevious, U>> for FrameEdit<ComposeFromSelector, U> {
//     fn from(value: FrameEdit<ComposeFromPrevious, U>) -> Self {
//         match value {
//             FrameEdit::Compose(ComposeFromPrevious {
//                 width,
//                 height,
//                 src,
//                 dst,
//             }) => FrameEdit::Compose(ComposeFromSelector {
//                 from_frame: FrameSelector::Last,
//                 width,
//                 height,
//                 src,
//                 dst,
//             }),
//             FrameEdit::Upload(u) => FrameEdit::Upload(u),
//         }
//     }
// }

#[derive(Debug, Clone, Default, Eq, Hash, PartialEq)]
pub struct PlacementRequest {
    pub offset_x: Option<u32>,
    pub offset_y: Option<u32>,
    // TODO: make this an enum
    pub cols: Option<u32>,
    pub rows: Option<u32>,
    pub x: Option<u32>,
    pub y: Option<u32>,
    pub z: Option<i32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// After placing an image on the screen the cursor must be moved to the right by the number of cols in the image placement rectangle and down by the number of rows in the image placement rectangle.
    /// This option sets the cursor movement policy to no movement for placing the current image.
    pub fix_cursor: bool,
    /// Create a *virtual* placement (`U=1`): a prototype that has no screen
    /// position of its own. Unicode placeholder cells resolve against it, which
    /// is how an image is anchored to text a multiplexer is free to move.
    pub virtual_placement: bool,
    /// A placement id to reuse instead of allocating one (`p=`).
    ///
    /// Placement ids are scoped to their image, so the same value on two images
    /// is two placements, not a conflict. Naming it lets a caller move an image
    /// swap onto a known placement id rather than one that changes per call.
    pub placement_id: Option<u32>,
    /// The cell the picture is drawn from, as `(row, column)`, one-based as the cursor escape
    /// wants it.
    ///
    /// The protocol has no key for a screen position: a real placement draws from wherever the
    /// cursor is. So this is not a control-data key but a cursor move written immediately before
    /// the placement, in the same write — a move that landed between two halves of an escape would
    /// put the picture somewhere else entirely.
    pub at: Option<(u16, u16)>,
    // TODO:
    // H, V
}

/// `escape`, with the cursor moved to `(row, col)` before it and put back after.
///
/// A placement draws from the cursor, so the cell it goes to is the cursor's position at that
/// moment. The other writer on this terminal keeps its own idea of where the cursor is and moves it
/// only when it believes it must, so the move has to be undone here: left where the placement
/// stopped, that writer's next run of cells lands there. One function so both placement paths — a
/// frame carrying pixels and a placement that only moves — cannot bracket differently.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn around_cursor(row: u16, col: u16, escape: &[u8]) -> Vec<u8> {
    let mut bytes = b"\x1b7".to_vec();
    bytes.extend_from_slice(crossterm::cursor::MoveTo(col, row).to_string().as_bytes());
    bytes.extend_from_slice(escape);
    bytes.extend_from_slice(b"\x1b8");
    bytes
}

impl PlacementRequest {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn place(
        self,
        image_id: Id,
        id: Id,
        action: &'static str,
    ) -> (ReplyFuture, PlacementHandle) {
        (
            self.exec_place(image_id, id, action),
            PlacementHandle {
                id: DynId::new(id),
                request: Arc::new(self),
            },
        )
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn exec_place(&self, image_id: Id, id: Id, action: &'static str) -> ReplyFuture {
        let request = Message::new() //
            .cd('a', action)
            .cd('i', image_id)
            .cd('p', id)
            .cd_opt('X', self.offset_x)
            .cd_opt('Y', self.offset_y)
            .cd_opt('c', self.cols)
            .cd_opt('r', self.rows)
            .cd_opt('x', self.x)
            .cd_opt('y', self.y)
            .cd_opt('z', self.z)
            .cd_opt('w', self.width)
            .cd_opt('h', self.height)
            .cd_if(self.fix_cursor, 'C', 1)
            .cd_if(self.virtual_placement, 'U', 1);

        // The move goes out with the placement it positions, in one write: a move written
        // separately could land after another writer's bytes, and the picture would be drawn from
        // wherever that left the cursor.
        //
        // It is bracketed by `\x1b7` and `\x1b8`, which save and restore the cursor, and that is
        // not tidiness: the other writer on this terminal tracks the cursor itself and moves it
        // only when it believes it has moved. Left where the placement put it, that writer's next
        // run of cells with no move of its own lands there — a dock label over the pane's corner.
        match self.at {
            Some((row, col)) => {
                let aident = request.ident();
                let diagnostic = Diagnostic::of(&request);
                writer::send(around_cursor(row, col, &request.into_escape()));
                ReplyFuture::new(aident, diagnostic)
            }
            None => request.send(),
        }
    }

    // /// Adds attribute related cds
    // fn add_cds(&self, a: Action) -> Action {
    //     a // add cds
    //         .cd("i", self.image.as_ref().unwrap().read().unwrap().id)
    //         .cd_opt("X", self.offset_x)
    //         .cd_opt("Y", self.offset_y)
    //         .cd_opt("c", self.cols)
    //         .cd_opt("r", self.rows)
    //         .cd_opt("x", self.x)
    //         .cd_opt("y", self.y)
    //         .cd_opt("z", self.z)
    //         .cd_opt("w", self.width)
    //         .cd_opt("h", self.height)
    //         .cd_if(self.fix_cursor.is_some(), "C", 1)
    // }
}

#[derive(Debug, Clone)]
/// Kitty Application Programming Command.
pub struct Message {
    cds: Vec<ControlData>,
    payload: Option<Vec<u8>>,
}

impl Message {
    // returns value for either I, or i. If both specified defaults to I.
    //
    // Private, because it returns `ActionIdent`, which is an implementation detail: it
    // exists so the reply router can tell a numbered image from an identified one, and a
    // caller has no use for the distinction.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn ident(&self) -> ActionIdent {
        // TODO: refactor
        self.cds
            .iter()
            .find_map(|cd| {
                if cd.0 == 'I' {
                    Some(ActionIdent::ImageNumber {
                        number: cd.1.parse().unwrap(),
                    })
                } else if cd.0 == 'i' {
                    Some(ActionIdent::ImageId {
                        id: cd.1.parse().unwrap(),
                    })
                } else {
                    None
                }
            })
            .unwrap()
    }
    // TODO: use async so this function isn't blocking forever
    /// Takes a byte iterator returns first parsed action consuming bytes along the way.
    /// If none found will block until the end of the iterator (usually on the program exit) and returns None
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn parse_next(buf: &mut std::iter::Peekable<impl Iterator<Item = u8>>) -> Option<Message> {
        Self::parse_next_with(buf, &mut std::io::sink())
    }

    /// [`Message::parse_next`], which also passes on the bytes that are not a reply.
    ///
    /// The descriptor a terminal answers on is the same one the keyboard arrives
    /// on, so what is *not* a reply is the user's input and has to be written
    /// somewhere. Nothing else changes: the same intro is matched, the same control
    /// data is parsed, the same message comes back.
    ///
    /// A byte that looks like the start of an intro but does not become one is
    /// input and is forwarded, which is why the candidate is held rather than
    /// written immediately: an `ESC` alone is the beginning of every sequence a
    /// keyboard sends, and forwarding it the moment it is read would split a key.
    ///
    /// TODO: the search for an intro is a byte-at-a-time loop, which is what makes
    /// it obviously correct and not fast. A real one scans with a `memchr` and
    /// copies the runs between replies in bulk.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn parse_next_with(
        buf: &mut std::iter::Peekable<impl Iterator<Item = u8>>,
        forward: &mut impl std::io::Write,
    ) -> Option<Message> {
        const ESC: u8 = b'\x1b';
        while let Some(b) = buf.next() {
            // Only start parsing with the correct initial sequence
            if b == ESC {
                // The two bytes after an `ESC` decide whether this is a reply or a
                // key. They are read here either way, so the ones that were not an
                // intro go on rather than being eaten: an arrow key starts with
                // `ESC` too, and dropping what was read would type `\x1b` and lose
                // the rest of the key.
                let second = buf.next()?;
                let third = buf.next()?;
                if second == b'_' && third == b'G' {
                    let mut a = Message::new();
                    // Protocol doesn't have zero control data operations,
                    // so it's safe to assume in a valid reply at least one ControlData will be parsed
                    while let Some(cd) = ControlData::parse(buf) {
                        a = a.push_cd(cd);

                        match buf.next()? {
                            b';' => break,
                            b',' => continue,
                            _ => return None,
                        };
                    }

                    let mut payload = String::new();
                    while let Some(b) = buf.next() {
                        if b == ESC && buf.next()? == b'\\' {
                            return Some(a.payload(payload));
                        }

                        payload.push(b as char);
                    }
                } else {
                    // Not a reply, so these three bytes are input.
                    let _ = forward.write_all(&[b, second, third]);
                    let _ = forward.flush();
                }
            } else {
                // Not an intro, so it is the user's input and goes straight on. The
                // error is dropped rather than propagated because this returns an
                // `Option`: a forward with nowhere to go is not a parse failure.
                // Flushed per byte because the reader is an interactive program
                // waiting on a keystroke, and a held byte is a key that was not typed.
                let _ = forward.write_all(&[b]);
                let _ = forward.flush();
            }
        }

        None
    }
    // fn parse_next(
    //     // TODO: maybe use generics
    //     bytes: &mut std::io::Bytes<BufReader<impl Read + Send + 'static>>,
    // ) -> Option<Action> {
    //     todo!()
    // }

    // This is private, users are supposed to use Controller for the manual actions, this guarantees that the router is configured.
    // TODO: make this take initial action keys
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn new() -> Message {
        Message {
            cds: vec![],
            payload: Some(vec![]),
        }
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn payload(mut self, payload: impl Into<Vec<u8>>) -> Self {
        self.payload.replace(payload.into());
        self
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn get_from_key(&self, key: char) -> Option<String> {
        self.cds
            .iter()
            .find(|cd| cd.0 == key)
            .map(|cd| cd.1.clone())
    }

    // TODO: Narrow the scope of the value
    /// Takes ownership
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn cd(self, key: char, value: impl Display) -> Self {
        self.push_cd(ControlData(key, value.to_string()))
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn cd_opt(self, key: char, value_o: Option<impl Display>) -> Self {
        if let Some(value) = value_o {
            self.push_cd(ControlData(key, value.to_string()))
        } else {
            self
        }
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn cd_if(self, condition: bool, key: char, value: impl Display) -> Self {
        if condition {
            self.push_cd(ControlData(key, value.to_string()))
        } else {
            self
        }
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn push_cd(mut self, cd: ControlData) -> Self {
        self.cds.push(cd);
        self
    }

    // TODO: implement chunking
    /// execute the command
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn send(self) -> ReplyFuture {
        self.send_medium(true)
    }

    /// Execute the command, chunking the payload only when it is inline.
    ///
    /// A local medium (`t=s`, `t=f`) carries an object name rather than data, so
    /// it is one command by construction: the `m` key is meaningless for it and
    /// splitting it would hand the terminal a fragment of a name. `inline` says
    /// which of the two this is.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn send_medium(mut self, inline: bool) -> ReplyFuture {
        const CHUNK_SIZE: usize = 16 * 1024;
        const LOCK: Mutex<()> = Mutex::new(());

        // TODO: might be missed because of mismatching spaces
        let is_frame_edit = self.cds.contains(&ControlData('a', "f".to_string()));

        let diagnostic = Diagnostic::of(&self);
        let payload = self.payload.take().unwrap_or_default();
        let aident = self.ident();

        if !inline {
            // One command, no chunk state, and no `m` key. The lock is taken as
            // a binding so it lives to the end of the block.
            let lock = LOCK;
            let guard = lock.lock().unwrap();
            self.payload(payload).send_raw(false);
            drop(guard);
            return ReplyFuture::new(aident, diagnostic);
        }

        let mut chunks = payload.chunks(CHUNK_SIZE).into_iter().peekable();

        // Critical section goes here
        {
            let lock = LOCK;
            let l = lock.lock().unwrap();

            self.payload(chunks.next().unwrap_or_default())
                .cd_if(chunks.peek().is_some(), 'm', 1)
                .send_raw(false);

            while let Some(chunk) = chunks.next() {
                Message::new()
                    .cd('m', if chunks.peek().is_some() { 1 } else { 0 })
                    .cd_if(is_frame_edit, 'a', "f")
                    .payload(chunk.to_vec())
                    .send_raw(false);
            }

            drop(l)
        }

        // TODO: maybe do in the critical section.
        ReplyFuture::new(aident, diagnostic)
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn send_raw(mut self, no_reply: bool) {
        // CRITICAL: this is not supposed to be here.
        //
        // Every caller passes `false`, so every command asks the terminal for a
        // reply, which is correct: the router reads this process's stdin, and the
        // acks are what completes an awaited transfer.
        self = self.cd_if(no_reply, 'q', 2);
        let bytes = self.into_escape();
        // Through the writer, not straight to fd 1. A wrapper that serializes
        // several writers of one terminal (`tui`) installs a sink here, and
        // writing around it would race the wrapped command's bytes: an escape
        // could land in the middle of a line the command is printing.
        writer::send(bytes);
    }

    /// The escape sequence this message encodes to, exactly as it goes on the wire.
    ///
    /// Separated from the write so the encoding can be asserted without a
    /// terminal: `\x1b_G<cds>;<payload>\x1b\\`.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn into_escape(self) -> Vec<u8> {
        let cds = self
            .cds
            .iter()
            .map(|cdv| cdv.format())
            .collect_vec()
            .join(",");
        // The payload is base64 (or a fragment of it), so it is already ASCII.
        let payload = String::from_utf8(self.payload.unwrap_or_default()).unwrap();
        format!("\x1b_G{cds};{payload}\x1b\\").into_bytes()
    }
}

/// The operation and its arguments, as the control data spells them: `a=T,i=7,p=1`.
///
/// The payload is deliberately not printed: it is base64 of pixel data or an object
/// name, and neither answers the question a failure raises, which is which command
/// was refused and with what arguments.
impl Display for Message {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            self.cds
                .iter()
                .map(|cd| cd.format())
                .collect_vec()
                .join(",")
        )
    }
}
#[derive(thiserror::Error, Debug)]
pub enum TGPError {
    #[error("Entity was evicted")]
    Evicted(Box<dyn Restorable>),
    #[error("Entity you are trying to use was indirectly or directly deleted")]
    Deleted(Box<dyn Restorable>),
    /// The terminal refused a command.
    ///
    /// Both halves are kept because neither is enough on its own: the answer is a
    /// sentence about the thing (`ENOENT: image not found`), and the command says
    /// which image, and whether it was a transmit or a placement that asked for it.
    #[error("Terminal emulator returned an error: {terminal_reply} (for {diagnostic})")]
    Unknown {
        terminal_reply: String,
        diagnostic: Diagnostic,
    },

    #[error(transparent)]
    ImageProcessing(#[from] image::ImageError),

    #[error(transparent)]
    Utf8Error(#[from] std::str::Utf8Error),

    #[error("shared memory: {0}")]
    Shm(String),
}

impl TGPError {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn restore_restorable(self) -> Res<()> {
        match self {
            TGPError::Evicted(mut entity) =>
            // try renewing everything we can.
            {
                entity.restore(true)
            }
            e => Err(e),
        }
    }
}

// TODO:
// enum Medium {
//     Direct,
//     File,
//     TempFile,
//     Shm,
// }

// TODO:
// The PNG format is specified using the f=100 key. The width and height of the image will be read from the PNG data itself. Note that if you use both PNG and compression, then you must provide the S key with the size of the PNG data.
/// One control-data key and its value, as it appears in an escape (`i=31`).
///
/// Public because [`Format::to_cd`] returns one, and a public trait method cannot return a
/// type the caller cannot name — a caller writing its own `Format` has to be able to
/// construct one. The fields stay private: what a caller needs is to build one, not to
/// reach inside it.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlData(char, String);

impl ControlData {
    /// A key and its value.
    ///
    /// The fields are private, so this is the only way to build one from outside — which is
    /// what a caller implementing [`Format`] needs, since `to_cd` has to return the format's
    /// `f=` key.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new(key: char, value: impl Display) -> Self {
        Self(key, value.to_string())
    }

    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn format(&self) -> String {
        format!("{}={}", self.0, self.1.trim())
    }

    /// Takes an iter and consumes first <k>=<v> terminated by either `,` or `;` (terminators aren't consumed)
    /// returns parsed struct
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn parse(buf: &mut std::iter::Peekable<impl Iterator<Item = u8>>) -> Option<Self> {
        let k = buf.next()?;

        if !matches!(buf.next(), Some(b'=')) ||
            // assert at least one byte for the value
            buf.peek().is_none()
        {
            return None;
        };

        let mut v = String::new();
        while let Some(b) = buf.next() {
            v.push(b as char);

            let peek = *buf.peek()?;
            if peek == b';' || peek == b',' {
                break;
            }
        }

        Some(ControlData(k as char, v))
    }
}

#[cfg(test)]
#[path = "../tests/unit/messages.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/cursor_recovery.rs"]
mod cursor_recovery;

#[cfg(test)]
#[path = "../tests/unit/diagnostic.rs"]
mod diagnostic;

#[cfg(test)]
#[path = "../tests/unit/leak.rs"]
mod leak;
