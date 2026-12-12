//! One window's picture, and the operations that move it.
//!
//! A picture does one of three things: it is placed where the cells are, it
//! is taken off the screen because its cells went away, or it is put back when
//! they come back. Those are [`VideoStream::update`], [`VideoStream::hide`] and
//! [`VideoStream::show`], and the frame a picture is under travels with it —
//! without it, putting a picture back means asking the program for a frame it
//! has no reason to send.
//!
//! The pixels are never owned here: they live in the image on the terminal's
//! side, and what is kept in memory is the means to place it again. A decoded
//! frame arrives from outside, travels straight to the terminal, and what
//! survives is the acknowledgement, not the picture.

use easytgp::{DynImage, Format, ImageRequest, PendingTransfer, PlacementRequest};
use tokio_util::time::FutureExt;
use wire::message::FramePosition;

use crate::error::Result;
use crate::proxy::Position;

/// How long to wait for a terminal to acknowledge an image transmit.
///
/// Short on purpose: this wait is what stands between two frames, and an acknowledgement
/// that has not arrived by the time the next frame is ready belongs to a terminal that is
/// already behind. Past it the frame goes out anyway — a picture one frame late beats a
/// pane that stops moving to wait for one.
///
/// `pub(crate)` because the error's `From<Elapsed>` turns a timeout into this duration's variant.
pub(crate) const TRANSMIT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(100);

/// The z index a window's picture is drawn at.
///
/// Strictly below `INT32_MIN / 2`, which is the band `docs/kitty-graphics-protocol.rst` says is
/// drawn under cells with non-default backgrounds as well as under the text. A window's box is
/// full of non-default backgrounds — the client draws them to mark where the picture goes — so
/// anything at or above that boundary would be covered by the very cells it is placed behind.
///
/// The order comes from the gui, which is the side with a window manager: it sends a rank per
/// frame, `0` being furthest away and larger being closer to the user. That rank is shifted into
/// the band, so the order is the gui's and only the position is this side's business.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub(crate) fn stacking(z: u32) -> i32 {
    // The band is the whole lower half of the range, so a rank large enough to saturate is not one
    // the gui can produce: the furthest it could go is the front of the band, which is where
    // saturating puts it.
    const FLOOR: i32 = i32::MIN;
    const CEILING: i32 = i32::MIN / 2 - 1;
    let rank = i32::try_from(z).unwrap_or(i32::MAX);
    FLOOR.saturating_add(rank).min(CEILING)
}

/// The placement everything about a picture hangs off, paired with its image.
///
/// Distinct from [`crate::session::image_id`] because the two are different facts: the image is
/// the pixels, the placement is the box they are fitted into.
pub const PLACEMENT_ID: u32 = 98;

/// The placement a frame asks for, and the one a hidden picture is put back with.
///
/// One shape for both, because they are the same picture coming back to the same box: `at` is
/// where the scan found the cells this time around, and everything else is the frame's own
/// rank and box.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn placement_request(at: Position, frame: FramePosition) -> PlacementRequest {
    let FramePosition { z, cols, rows, .. } = frame;
    let crop = crop_pixels(cols, rows);
    PlacementRequest {
        // The box the picture is scaled into, in cells. Commented out: the fit preserves the
        // picture's aspect, so a picture whose aspect does not match the box is drawn at a size
        // the box never asked for.
        // cols: Some(cols),
        // rows: Some(rows),
        // `x`/`y`/`w`/`h` are the source rectangle: the terminal shows that part of the image
        // and nothing else, with no scaling. The window's own box, in the picture's pixels.
        x: crop.map(|c| c.0),
        y: crop.map(|c| c.1),
        width: crop.map(|c| c.2),
        height: crop.map(|c| c.3),
        // Behind the text *and* behind the cell backgrounds, so a window's picture cannot
        // cover another window's content. Ordered among windows by `z`, which is what
        // `stacking` is for.
        z: Some(stacking(z)),
        placement_id: Some(PLACEMENT_ID),
        // A real placement draws at the cursor, and nothing here is virtual: the
        // cells are the window's own area, so the picture goes where the cursor is
        // put.
        virtual_placement: false,
        // Without this the terminal moves the cursor by the placement's own box
        // after placing, once per frame: on a stream that is a scroll per frame.
        fix_cursor: true,
        // The picture is drawn from the cursor rather than from a key, so the cell it goes to
        // *is* the placement: the protocol has no field for a screen position, which is why
        // this is a cursor move. It rides the same write as the escape, and the writer puts
        // the cursor back afterwards, so nothing lands between the move and the picture it
        // positions and nothing is left moved.
        at: Some((at.1, at.0)),
        ..Default::default()
    }
}

/// The source rectangle a window's `cols` x `rows` cells cover, in the picture's own pixels.
///
/// The one place the two units meet: a cell is `ws_xpixel / ws_col` across and `ws_ypixel /
/// ws_row` down, so a box measured in cells becomes a crop in pixels. `None` when the terminal
/// cannot say its size: a crop nobody measured is a picture cut at an invented size, and the
/// natural size is the honest answer.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn crop_pixels(cols: u32, rows: u32) -> Option<(u32, u32, u32, u32)> {
    let ws = match shared_utils::resize::size() {
        Ok(ws) => ws,
        Err(e) => {
            log::warn!("the terminal's size cannot be read for a crop: {e}");
            return None;
        }
    };
    let cell = |pixels: u16, cells: u16| {
        u32::from(pixels) / u32::from(cells).max(1)
    };
    let (width, height) = (
        cell(ws.ws_xpixel, ws.ws_col),
        cell(ws.ws_ypixel, ws.ws_row),
    );
    (width > 0 && height > 0).then_some((0, 0, cols * width, rows * height))
}

/// One window's picture: what state it is in, and the operations that move it.
///
/// Generic over the medium, which is fixed when the session is built: a caller that knows its
/// terminal cannot map a shared memory object picks [`easytgp::Png`], and one that knows it can
/// picks [`easytgp::Shm`]. Neither pays for the other's branch, and the choice is a type rather
/// than a flag.
///
/// `Shown` and `Hidden` carry the frame the picture was placed under — where it sits and how
/// big it is — so a picture can be put back without a frame arriving or the program being
/// asked for one. A window that is not on screen sends no frames at all.
///
/// An `Option` could not say the difference that matters. A window that has not drawn has
/// no picture anywhere; a window whose cells went away has one — the pixels are still here,
/// the terminal was told to drop it — and coming back has to put it up again. Folded into
/// `None`, the second was treated as the first, and the returning pane stayed blank until
/// the program was given a reason to draw.
pub enum VideoStream<F: Format> {
    /// Nothing drawn yet, so there is nothing to place: every window starts here.
    Nothing,
    /// The frame's transmit is on the wire; this is the wait for the terminal's acknowledgement.
    ///
    /// The future is kept rather than awaited where it is made, so one slow acknowledgement
    /// does not stall every frame behind it. It is waited on by whichever operation needs the
    /// image next — the following frame, `hide`, `show`, or the window's drop — which also
    /// means the acknowledgement wait moves there rather than into the frame path.
    Shown(PendingTransfer<F>, FramePosition),
    /// Taken off the terminal, with the request that can put it back and the frame it was
    /// placed under.
    ///
    /// The request is what came back from [`DynImage::delete`]: the pixels survive the
    /// delete, so putting the picture up again costs one command where re-encoding a frame
    /// costs a memcpy of every pixel.
    Hidden(ImageRequest<F>, FramePosition),
}

impl<F: Format> VideoStream<F> {
    /// Take the picture off the terminal, keeping what can put it up again.
    ///
    /// The whole of the move is here because only the enum can do it: `delete` consumes the
    /// image, and the image lives inside the variant, so it has to be taken out before it can
    /// be given away. Obtaining it means waiting for the frame's acknowledgement, if it has
    /// not arrived yet; one that does not arrive in time leaves the picture where it is and
    /// the session carrying on.
    ///
    /// `ready` is a picture decoded for a frame whose cells are not on screen yet. There is
    /// nothing of it to take down, but the request is all that exists of that frame, and
    /// dropped here it is a window that stays blank until its program draws again. Stored as
    /// [`VideoStream::Hidden`], it is placed by the reconcile that next finds the cells.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn hide(
        &mut self,
        ready: Option<(ImageRequest<F>, FramePosition)>,
    ) -> Result<()> {
        let taken = std::mem::replace(self, VideoStream::Nothing);
        *self = match taken {
            VideoStream::Shown(pending, placed) => {
                let image = pending.timeout(TRANSMIT_TIMEOUT).await??;
                // The placement goes whether or not a newer picture replaces it: an image left
                // where its cells used to be is a picture over text that has moved on.
                let deleted = image.delete();
                match ready {
                    Some((request, frame)) => VideoStream::Hidden(request, frame),
                    None => VideoStream::Hidden(deleted, placed),
                }
            }
            VideoStream::Nothing => match ready {
                Some((request, frame)) => VideoStream::Hidden(request, frame),
                None => VideoStream::Nothing,
            },
            hidden @ VideoStream::Hidden(..) => match ready {
                Some((request, frame)) => VideoStream::Hidden(request, frame),
                None => hidden,
            },
        };
        Ok(())
    }

    /// Whether the picture is off the terminal right now.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn is_hidden(&self) -> bool {
        matches!(self, VideoStream::Hidden(_, _))
    }

    /// Remember the frame the next placement is under.
    ///
    /// `Nothing` has nowhere to hang it and nothing to remember: the first frame that carries
    /// pixels sets the picture's frame itself, and one that does not has nothing to place.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub(crate) fn set_frame_position(&mut self, frame: FramePosition) {
        match self {
            VideoStream::Shown(_, slot) | VideoStream::Hidden(_, slot) => *slot = frame,
            VideoStream::Nothing => {}
        }
    }

    /// Wait for the stored transmit's acknowledgement and take its image out.
    ///
    /// The one safe way to consume the future a frame left behind: awaiting it is what makes
    /// the image obtainable, and the image is what `delete` and `retransplace` need. The wait
    /// itself is bounded by [`TRANSMIT_TIMEOUT`]; when it passes, the frame is already lost
    /// and the next one matters more, so there is no image and the caller carries on.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    async fn take_shown(&mut self) -> Result<Option<(DynImage<F>, FramePosition)>> {
        match std::mem::replace(self, VideoStream::Nothing) {
            VideoStream::Shown(pending, frame) => {
                match pending.timeout(TRANSMIT_TIMEOUT).await {
                    Ok(Ok(image)) => Ok(Some((image, frame))),
                    Ok(Err(e)) => Err(e.into()),
                    Err(_) => {
                        tracing::debug!(
                            "a picture's transmit was not acknowledged in {TRANSMIT_TIMEOUT:?}; \
                             carrying on without it"
                        );
                        Ok(None)
                    }
                }
            }
            other => {
                *self = other;
                Ok(None)
            }
        }
    }

    /// Put the picture up again at `at`.
    ///
    /// Where it goes is the frame it was last placed under — this does not ask the program for
    /// a new one — rebased onto `at`, so a pane whose cells came back anywhere shows its picture
    /// where they are now.
    ///
    /// Both forms keep their pixels, so neither needs the client to draw anything: a shown
    /// image re-sends what it holds, and a hidden one travels back up from the request the
    /// delete handed over. `Nothing` is a window between opening and its first frame, which
    /// has no picture to raise.
    ///
    /// A transmit, never a placement. A placement names an image the terminal may have
    /// dropped, and it answers `ENOENT` when it has — a failure with no recovery in it,
    /// since a placement carries no pixels.
    ///
    /// The new transmit is not waited on here either: it is stored, and the next operation
    /// waits on it.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn show(&mut self, image_id: u32, at: Position) -> Result<()> {
        let placed = match std::mem::replace(self, VideoStream::Nothing) {
            VideoStream::Nothing => None,
            VideoStream::Shown(pending, frame) => {
                match pending.timeout(TRANSMIT_TIMEOUT).await {
                    Ok(Ok(image)) => Some((image.retransplace(placement_request(at, frame))?, frame)),
                    Ok(Err(e)) => return Err(e.into()),
                    Err(_) => {
                        tracing::debug!(
                            "a picture's transmit was not acknowledged in {TRANSMIT_TIMEOUT:?}; \
                             not put back"
                        );
                        None
                    }
                }
            }
            VideoStream::Hidden(request, frame) => Some((
                request
                    .temp_remove_this_api_maybe_resend_shm()?
                    .transplace(image_id, placement_request(at, frame)),
                frame,
            )),
        };
        let Some((pending, frame)) = placed else {
            return Ok(());
        };
        *self = VideoStream::Shown(pending, frame);
        Ok(())
    }

    /// Transmit a freshly decoded frame under the window's image id, and place it.
    ///
    /// This is the common case, once per frame with pixels in it. One command, not two:
    /// transmitting and placing separately leaves the image on screen with nothing drawing it
    /// in between — the terminal frees an image's placements when its data is replaced — and
    /// that gap is a round trip wide, which is a visible flicker on every frame.
    ///
    /// The previous frame's acknowledgement is waited on here, not this frame's own: the
    /// command goes out and the wait for the answer is left for the next operation, which
    /// had a frame interval in which it could arrive. One that still has not arrived after
    /// [`TRANSMIT_TIMEOUT`] is given up on: the picture it belongs to is already behind, and
    /// this frame going out matters more.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub async fn update(
        &mut self,
        image_id: u32,
        at: Position,
        frame: FramePosition,
        request: ImageRequest<F>,
    ) -> Result<()> {
        // The new frame replaces the picture under the same id: a delete and a fresh transmit
        // is a frame with nothing on the screen, so the image that is already up is the one
        // that carries the new pixels.
        let placement = placement_request(at, frame);
        let pending = match self.take_shown().await? {
            Some((image, _)) => image.retransplace2(image_id, placement, request),
            None => request.transplace(image_id, placement),
        };
        *self = VideoStream::Shown(pending, frame);
        Ok(())
    }
}
