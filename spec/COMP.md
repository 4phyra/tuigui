# COMP — tuigui's own Wayland compositor

Status: built. The headless session is `crates/wayland` (Smithay, pumped by
`WaylandServer::step`); the window tree and placement are `crates/compositor`.
Capture is shm-only. XWayland is wired up (`crates/wayland/src/handlers/xwayland.rs`)
but whether it is exercised is unverified.

## Why

The ancestor of this was `crates/cage`, an external wlroots `cage` in headless
mode with a separate screencopy client and virtual input devices — a process
boundary with protocol round-trips in both directions. It is gone. Owning the
compositor deletes the boundary: the frame being presented is already in our
address space, so "capture" is a buffer read, and input injection is a direct
event dispatch into the seat.

## Shape

What it is, from the caller's side — `gui` wraps all of this in
`crates/gui/src/windowing/wayland.rs`:

```rust
let mut server = WaylandServer::new(options)?;   // headless, private socket
server.spawn(path)?;                             // the child's WAYLAND_DISPLAY points at it
server.step(timeout);                            // the caller's loop is the session's heartbeat
let frame = window.capture();                    // the newest committed frame, if any
```

`spawn` launches the binary with `WAYLAND_DISPLAY` pointing at the
compositor's private socket. The first committed window is handed over through
`take_root_receiver`, so the caller never sees a half-alive client. `capture`
lives on `crates/wayland`'s `Window` and hands out the newest committed frame.

## Who uses it

`gui` is the only caller: given a program to run, it starts the session, runs
the program inside it, and sends the captured window as frames
(`crates/gui/src/windowing/wayland.rs`, over `crates/wayland`).

## What the capture can read

Two kinds of picture arrive, and `capture()` hands both out
(`crates/wayland/src/window.rs`):

- **wl_shm buffers** are copied into an owned `Vec<u8>` at commit time.
- **linux-dmabuf buffers** (EGL/render-node clients: kitty, foot's GL path,
  `weston-flower`) are not copied at all. The buffer is held and handed to the
  encoder as a `codecs::Dmabuf`; the GPU imports it (VAAPI) and converts it.

The advertised dmabuf set is exactly what the encoder takes: `ARGB8888`,
`XRGB8888` and `NV12`, linear modifiers only. Tiled modifiers are not
advertised, because FFmpeg's DRM import does not take them here; a client that
commits one anyhow fails the import with an error naming the format, rather
than capturing black. The JPEG path is CPU by nature: it maps a *linear* plane
and copies it, and refuses anything else.

## Window policy

**The first toplevel is the window; a second one is a sibling, not a rejection.**
`admit_into_root_client` (`crates/wayland/src/handlers/xdg_shell.rs`) admits
every toplevel into the root client's tree: the first fills the pane, later
ones are proposed the default size and placed by `crates/compositor` (centred,
stacked above, each with its own rank). Popups are admitted the same way and
placed inside their parent's box at the offset their positioner asked for.
Subsurfaces of a window are not placed at all today: a child surface's buffer
is dropped rather than composited, on the grounds that a missing decoration is
a smaller fault than a frame that flickers.

## Architecture

### Backend

Software compositing only — there is no GPU renderer. Smithay's compositor,
xdg-shell, shm, linux-dmabuf, seat and XWayland frontends are driven by
`WaylandServer::step`, which the caller's loop calls; there is no dedicated
compositor thread. The output is created once, headless, at the size in
`Options::resolution`, with a frame-callback emulator firing `done()` so clients
keep drawing.

The size a window is configured with is `Options::default_window_size` (the
pane, for the root; the default window size for later toplevels), and a window
that commits at any other size replaces it.

`zwp_linux_dmabuf_v1` is advertised on the first `/dev/dri/renderD*` node, with
linear `ARGB8888`, `XRGB8888` and `NV12` only. An import is accepted without a
renderer import: the advertised set is exactly what the encoder takes, so there
is nothing the acceptance promises that the encode cannot honour. On a machine
with no render node the global is not published and clients keep `wl_shm`.

### Capture

There is no render pass and no GL read-back. A committed buffer is either copied
or held, depending on which kind it is:

1. `crates/wayland/src/handlers/compositor.rs` takes the attached buffer. A
   `wl_shm` buffer is copied by `map_rgba` (`crates/wayland/src/utils.rs`) into
   an owned `Vec<u8>`, row by row (shm pools may be sparse, so the stride is
   never assumed to make rows contiguous). A dmabuf is described as it is.
2. `Window::capture()` (`crates/wayland/src/window.rs`) hands out the newest
   committed frame as a `wire::Frame` — `Pixels { pixels, width, height }` or
   `Dmabuf { dmabuf }` — taking it rather than copying it. Reading it is what
   releases the `wl_buffer` and fires the frame callbacks, so the client draws
   again as soon as its picture has been read.

From there the encoder takes either form through one entry point,
`Encoder::encode(&wire::Frame, ..)`. AV1 takes the dmabuf on the GPU: an
`ARGB8888`/`XRGB8888` buffer is imported as a VAAPI surface and converted to
NV12 by `scale_vaapi`; an `NV12` buffer at the coded size is mapped straight
into the encoder. JPEG maps a linear plane and copies it, because a JPEG is CPU
work by nature. There is no CPU BGRA→NV12 conversion on the AV1 path and no
software fallback.

### Input

We own the seat, so injection is direct:

- keyboard: synthesize `KeyPress/Release` keycodes (evdev codes + 8) through
  Smithay's `KeyboardHandle` input flow,
- pointer: `pointer_motion_absolute` + `pointer_button` + axis events through
  `PointerHandle`,
- scroll: pointer axis events, `AxisSource::Wheel`.

### Admission path

xdg_shell `get_xdg_toplevel` → `admit_into_root_client`: the first toplevel
fills the pane; later ones are pushed onto the root client's tree and reported
to `crates/compositor`, which places them. Subsurface commits are dropped.

### Threading

Smithay state (`State`) is owned by `WaylandServer` and advanced synchronously
by `step`, which the caller — the frame loop — drives. There is nothing to
send or wait on: capture is a read of the committed frame the commit path
already copied, and input is queued onto the window and dispatched on the next
`step`.

## Frame source integration

`crates/gui/src/windowing/wayland.rs` is that integration: it starts the
session, spawns the program, captures frames on the window's cadence, encodes
each as AV1 (the hardware codec; JPEG with `--jpeg`) and hands it to the
link, and routes this client's keyboard and pointer into the window.

Input reaches the program. Keys and pointer events are decoded from the
terminal's sequences in `gui` (`windowing/event_map.rs`) and queued onto the
window; pointer reporting is on by default, with `--dbg-no-mouse` to turn it
off. End-to-end pointer verification with a real terminal is unverified.
