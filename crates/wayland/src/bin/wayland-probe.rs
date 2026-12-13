//! A Wayland client built for this crate's tests.
//!
//! It answers the session like a real client does, and can pretend to be each of
//! the clients a real one might be where scaling is concerned: one that reads the
//! fractional scale and declares a viewport destination, one that reads it and has
//! no viewporter to declare anything with, one that pads its buffer, one that only
//! knows the integer scale, and one that ignores both and draws at the size it was
//! configured with.
//!
//! Every fact a test asserts on is one line, so the test never has to ask:
//!
//! ```text
//! PROBE configure 2455x1018
//! PROBE scale 1.25
//! PROBE buffer 3069x1273
//! PROBE destination 2455x1018
//! PROBE committed
//! PROBE released
//! ```
//!
//! `TUIGUI_PROBE` picks the behaviour (`plain`, `fractional`, `fractional-bare`,
//! `padded`, `integer`, `double`); `TUIGUI_PROBE_DMABUF` commits a dmabuf rather
//! than a shared-memory buffer, which is what the import tests need.
//!
//! The picture is four quadrants of distinct colour, so a test can tell a frame
//! that is the client's buffer from one that was cropped, stretched or padded.

#![cfg(target_os = "linux")]

use std::os::unix::io::AsFd;

use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

/// How this client treats the scale it is told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// No scale handling: the buffer is the configure's size, one pixel a unit.
    Plain,
    /// Fractional scale, declared back through a viewport destination.
    Fractional,
    /// Fractional scale with no viewporter: a 1.25 buffer and nothing to say about it.
    FractionalBare,
    /// Fractional scale, with the buffer padded wider than the destination.
    Padded,
    /// Only the integer `wl_output.scale`.
    Integer,
    /// Ignores both scales and commits `buffer_scale = 2`.
    Double,
}

impl Mode {
    fn from_env() -> Self {
        match std::env::var("TUIGUI_PROBE").as_deref() {
            Ok("fractional") => Mode::Fractional,
            Ok("fractional-bare") => Mode::FractionalBare,
            Ok("padded") => Mode::Padded,
            Ok("integer") => Mode::Integer,
            Ok("double") => Mode::Double,
            Ok(_) | Err(_) => Mode::Plain,
        }
    }

    fn uses_viewport(self) -> bool {
        matches!(self, Mode::Fractional | Mode::Padded)
    }

    fn uses_fractional(self) -> bool {
        matches!(self, Mode::Fractional | Mode::FractionalBare | Mode::Padded)
    }
}

/// The four colours of the pattern, one per quadrant.
fn quadrant(col: u32, row: u32, width: u32, height: u32) -> [u8; 3] {
    match (col * 2 >= width, row * 2 >= height) {
        (false, false) => [0xff, 0x00, 0x00],
        (true, false) => [0x00, 0xff, 0x00],
        (false, true) => [0x00, 0x00, 0xff],
        (true, true) => [0xff, 0xff, 0x00],
    }
}

#[derive(Default)]
struct Probe {
    mode: Option<Mode>,
    /// The size the session configured, in its own units.
    configure: Option<(u32, u32)>,
    /// The serial the last xdg_surface configure carried.
    serial: u32,
    /// The integer the output advertised.
    output_scale: Option<i32>,
    /// The fraction the client was told, as the compositor sent it.
    fractional: Option<f64>,
    drawn: bool,
    released: bool,
}

impl Probe {
    /// The fraction this client draws at, as it would compute it.
    fn ratio(&self) -> f64 {
        match self.mode.expect("a mode") {
            Mode::Fractional | Mode::FractionalBare | Mode::Padded => {
                self.fractional.expect("a fractional scale before drawing")
            }
            Mode::Integer => f64::from(self.output_scale.expect("an output scale before drawing")),
            Mode::Plain => 1.0,
            Mode::Double => 2.0,
        }
    }

    /// The buffer this client commits, in pixels.
    fn buffer_size(&self, configure: (u32, u32)) -> (u32, u32) {
        let side = |units: u32| (f64::from(units) * self.ratio()).round() as u32;
        let (mut width, height) = (side(configure.0), side(configure.1));
        if self.mode == Some(Mode::Padded) {
            // A buffer wider than the picture it declares, which is what a client
            // padding its allocation looks like from this side.
            width += 259;
        }
        (width, height)
    }

    /// Whether it has everything it needs to draw.
    fn ready(&self) -> bool {
        let Some(mode) = self.mode else { return false };
        if self.configure.is_none() {
            return false;
        }
        match mode {
            Mode::Integer => self.output_scale.is_some(),
            Mode::Fractional | Mode::FractionalBare | Mode::Padded => self.fractional.is_some(),
            Mode::Plain | Mode::Double => true,
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            eprintln!("PROBE GLOBAL {name}: {interface} v{version}");
        }
    }
}

macro_rules! no_events {
    ($iface:ty) => {
        impl Dispatch<$iface, ()> for Probe {
            fn event(
                _: &mut Self,
                _: &$iface,
                _: <$iface as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}

no_events!(wl_compositor::WlCompositor);
no_events!(wl_surface::WlSurface);
no_events!(wl_shm::WlShm);
no_events!(wl_shm_pool::WlShmPool);
no_events!(wl_seat::WlSeat);
no_events!(wl_keyboard::WlKeyboard);
no_events!(wl_pointer::WlPointer);
no_events!(xdg_wm_base::XdgWmBase);
no_events!(zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1);
no_events!(zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1);
no_events!(wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
no_events!(wp_viewporter::WpViewporter);
no_events!(wp_viewport::WpViewport);

impl Dispatch<wl_output::WlOutput, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Scale { factor } => state.output_scale = Some(factor),
            // The physical size the output advertises. A session whose mode stopped matching
            // the logical size it configures would still give a client a sane configure, and
            // this is the number that shows it.
            wl_output::Event::Mode {
                width,
                height,
                refresh,
                ..
            } => {
                println!("PROBE mode {width}x{height}@{refresh}");
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            // The protocol sends the scale in 120ths, which is what keeps 1.25 exact.
            state.fractional = Some(f64::from(scale) / 120.0);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.serial = serial;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            // A zero side is the client's to choose; this client has nothing to
            // choose with, so it keeps the last size it was given.
            if width > 0 && height > 0 {
                state.configure = Some((width as u32, height as u32));
                println!("PROBE configure {width}x{height}");
            }
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.released = true;
        }
    }
}

/// A four-quadrant picture in shared memory, at `width` x `height`.
fn draw_shm(
    shm: &wl_shm::WlShm,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<Probe>,
    width: u32,
    height: u32,
) {
    let stride = (width * 4) as i32;
    let len = stride as usize * height as usize;
    let memfd =
        rustix::fs::memfd_create("wayland-probe", rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
    rustix::fs::ftruncate(&memfd, len as u64).expect("ftruncate");
    let mut mmap = unsafe {
        memmap2::MmapOptions::new()
            .len(len)
            .map_mut(&memfd)
            .expect("mmap")
    };
    for row in 0..height {
        for col in 0..width {
            let o = row as usize * stride as usize + col as usize * 4;
            let [r, g, b] = quadrant(col, row, width, height);
            mmap[o] = b;
            mmap[o + 1] = g;
            mmap[o + 2] = r;
            mmap[o + 3] = 0xff;
        }
    }
    mmap.flush().expect("flush mmap");
    let pool = shm.create_pool(memfd.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, width as i32, height as i32);
    surface.commit();
}

/// The same picture as a linear `ARGB8888` dmabuf, for the import tests.
fn draw_dmabuf(
    dmabuf: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<Probe>,
    width: u32,
    height: u32,
) {
    let stride = (width * 4) as i32;
    let len = stride as usize * height as usize;
    let memfd = rustix::fs::memfd_create("wayland-probe-dmabuf", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd");
    rustix::fs::ftruncate(&memfd, len as u64).expect("ftruncate");
    let mut mmap = unsafe {
        memmap2::MmapOptions::new()
            .len(len)
            .map_mut(&memfd)
            .expect("mmap")
    };
    for row in 0..height {
        for col in 0..width {
            let o = row as usize * stride as usize + col as usize * 4;
            let [r, g, b] = quadrant(col, row, width, height);
            mmap[o] = b;
            mmap[o + 1] = g;
            mmap[o + 2] = r;
            mmap[o + 3] = 0xff;
        }
    }
    mmap.flush().expect("flush mmap");

    let params = dmabuf.create_params(qh, ());
    // One plane, linear (modifier 0): the layout the session advertises.
    params.add(memfd.as_fd(), 0, 0, stride as u32, 0, 0);
    let buffer = params.create_immed(
        width as i32,
        height as i32,
        smithay::backend::allocator::Fourcc::Argb8888 as u32,
        zwp_linux_buffer_params_v1::Flags::empty(),
        qh,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, width as i32, height as i32);
    surface.commit();
}

fn main() {
    let mode = Mode::from_env();
    let dmabuf_mode = std::env::var_os("TUIGUI_PROBE_DMABUF").is_some();
    let conn = Connection::connect_to_env().expect("connect");
    let (globals, mut event_queue) =
        wayland_client::globals::registry_queue_init::<Probe>(&conn).expect("registry init");
    let qh = event_queue.handle();

    let compositor = globals
        .bind::<wl_compositor::WlCompositor, Probe, _>(&qh, 1..=6, ())
        .expect("bind compositor");
    let shm = globals
        .bind::<wl_shm::WlShm, Probe, _>(&qh, 1..=1, ())
        .expect("bind shm");
    let seat = globals
        .bind::<wl_seat::WlSeat, Probe, _>(&qh, 1..=9, ())
        .expect("bind seat");
    let wm_base = globals
        .bind::<xdg_wm_base::XdgWmBase, Probe, _>(&qh, 1..=6, ())
        .expect("bind xdg_wm_base");
    // Focus is given to a window with a keyboard and a pointer, which is what the
    // input tests need; the events themselves are not this client's subject.
    let _keyboard = seat.get_keyboard(&qh, ());
    let _pointer = seat.get_pointer(&qh, ());
    let dmabuf = dmabuf_mode.then(|| {
        globals
            .bind::<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, Probe, _>(&qh, 1..=4, ())
            .expect("bind linux-dmabuf, which the session advertised")
    });
    // The integer fallback is only read by the mode that has nothing else to go on.
    let _output = Some(
        globals
            .bind::<wl_output::WlOutput, Probe, _>(&qh, 1..=4, ())
            .expect("bind wl_output"),
    );
    let fractional = mode.uses_fractional().then(|| {
        globals
            .bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, Probe, _>(
                &qh,
                1..=1,
                (),
            )
            .expect("bind wp_fractional_scale_manager_v1")
    });
    let viewporter = mode.uses_viewport().then(|| {
        globals
            .bind::<wp_viewporter::WpViewporter, Probe, _>(&qh, 1..=1, ())
            .expect("bind wp_viewporter")
    });

    let surface = compositor.create_surface(&qh, ());
    // Asked for before the first commit: the preferred scale arrives on the object,
    // and a client that draws before it has one has guessed.
    let _fractional = fractional
        .as_ref()
        .map(|manager| manager.get_fractional_scale(&surface, &qh, ()));
    let viewport = viewporter
        .as_ref()
        .map(|viewporter| viewporter.get_viewport(&surface, &qh, ()));
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());

    // Initial commit (unconfigured); the configure comes back as an event.
    surface.commit();

    let mut state = Probe {
        mode: Some(mode),
        ..Probe::default()
    };
    loop {
        event_queue.blocking_dispatch(&mut state).expect("dispatch");
        if state.released && dmabuf_mode {
            println!("PROBE released");
            break;
        }
        if state.drawn || !state.ready() {
            continue;
        }
        let configure = state.configure.expect("ready means configured");
        let ratio = state.ratio();
        let (width, height) = state.buffer_size(configure);
        println!("PROBE scale {ratio}");
        println!("PROBE buffer {width}x{height}");
        if let Some(viewport) = &viewport {
            viewport.set_destination(configure.0 as i32, configure.1 as i32);
            println!("PROBE destination {}x{}", configure.0, configure.1);
        }
        if mode.uses_fractional() || mode == Mode::Double || mode == Mode::Integer {
            surface.set_buffer_scale(1);
        }
        xdg.ack_configure(state.serial);
        match &dmabuf {
            Some(dmabuf) => draw_dmabuf(dmabuf, &surface, &qh, width, height),
            None => draw_shm(&shm, &surface, &qh, width, height),
        }
        state.drawn = true;
        println!("PROBE committed");
    }
}
