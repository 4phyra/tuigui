//! The compositor's picture of one client's scene: a root window, subwindows, and
//! popups — some of them parented to another popup — each with its own colours.
//!
//! The client is `slint-scene`, a real Wayland program on Slint's winit backend (the
//! winit-0.31 branch): there a `PopupWindow` is a native popup, and winit asks the
//! compositor for a grab only when it holds an input serial, so an automated client
//! that nobody clicks still gets its popups mapped. Everything it opens is opened by
//! itself: nothing here clicks, so what the compositor knows is the answer to "does a
//! self-driving program's window tree arrive", not "did a person manage to open a
//! menu".
//!
//! The software renderer, because the compositor's capture reads shm and a GL client
//! would hand it a dmabuf.

#![cfg(all(target_os = "linux", feature = "scene"))]

use std::collections::HashMap;
use std::io::BufRead as _;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use wayland::{Options, WaylandServer, Window};
use wire::Frame;

type Rgb = (u8, u8, u8);
type Placed = (Arc<Window>, Option<Arc<Window>>);

/// The session's own log, printed so a failure says why a window was dropped rather
/// than only that none arrived.
struct Probe;

impl log::Log for Probe {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record) {
        let line = record.args().to_string();
        // Only what a window or popup says: the session's span events are one line per
        // step, and a failure report is read, not scrolled through.
        if line.contains("popup") || line.contains("window") || line.contains("client") {
            eprintln!("WAYLAND {} {line}", record.level());
        }
    }

    fn flush(&self) {}
}

static PROBE: Probe = Probe;

/// How long the client has to place its whole scene.
const DEADLINE: Duration = Duration::from_secs(12);
/// How far a captured corner may be from the colour the program asked for. Qt
/// converts through its own colour space and the compositor stores BGRA, so exact
/// equality is not the fact under test.
const TOLERANCE: i16 = 16;

#[test]
#[ignore = "the session places no popup yet; `just slint-test` runs this and shows the gap"]
fn a_self_driving_scene_places_windows_popups_and_nested_popups() {
    let _ = log::set_logger(&PROBE);
    log::set_max_level(log::LevelFilter::Info);
    let mut server = WaylandServer::new(Options {
        resolution: (960, 640),
        default_window_size: (480, 320),
        dpi: 1.0,
        use_x11: false,
        key_releases_reported: false,
    })
    .expect("a headless Wayland session");

    let runtime_dir =
        std::env::temp_dir().join(format!("tuigui-slint-scene-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&runtime_dir);
    std::fs::create_dir_all(&runtime_dir).expect("a runtime dir for Qt");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
            .expect("a private runtime dir");
    }

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_slint-scene"));
    command.env("XDG_RUNTIME_DIR", &runtime_dir);
    let words = server.spawn(command).expect("spawn the Slint scene");

    // The client's lines, drained for as long as it runs: a full pipe would stall it,
    // and the gradient lines are what the pixel assertions compare against.
    let (said, heard) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(words).lines() {
            let Ok(line) = line else { break };
            if said.send(line).is_err() {
                break;
            }
        }
    });

    let declared = declare_gradients(&mut server, &heard);
    let (tree, toplevels, popups) = wait_for_scene(&mut server, &declared, &heard);

    // Each toplevel is one of the declared gradients: top-left is `from`, bottom-right
    // is `to`. Seen exactly once each, so two windows are two pictures and not one.
    let mut seen: Vec<String> = Vec::new();
    for (window, _) in &toplevels {
        let (top_left, bottom_right) = pixels(&capture(&mut server, window), "a toplevel");
        let caption = declared
            .iter()
            .find(|(_, (from, to))| near(top_left, *from) && near(bottom_right, *to))
            .map(|(caption, _)| caption.clone())
            .unwrap_or_else(|| {
                panic!(
                    "a toplevel drew {top_left:?}..{bottom_right:?}, which is none of \
                     the declared gradients {declared:?}"
                )
            });
        assert!(
            !seen.contains(&caption),
            "two toplevels captured the same window's colours ({caption}); the scene has \
             three windows and each must be its own picture"
        );
        seen.push(caption);
    }
    assert_eq!(seen.len(), 3, "the three toplevels were captured");

    // Popups carry the same two colours, either way round: A is the parent's gradient
    // reversed, B and the nested one are the parent's own.
    let mut expected: Vec<(Rgb, Rgb)> = Vec::new();
    for (from, to) in declared.values() {
        expected.push((*from, *to));
        expected.push((*to, *from));
    }
    for (window, parent) in &popups {
        let (top_left, bottom_right) = pixels(&capture(&mut server, window), "a popup");
        assert!(
            expected
                .iter()
                .any(|(from, to)| near(top_left, *from) && near(bottom_right, *to)),
            "a popup on {parent_kind}, drew {top_left:?}..{bottom_right:?}, which is none of \
             the scene's gradients {expected:?}",
            parent_kind = parent_kind(parent),
        );
    }

    // The nested popups are the ones whose parent is itself a popup: that is the fact
    // the client asked Qt for and the compositor had to keep.
    let nested: Vec<&Placed> = popups
        .iter()
        .filter(|(window, _)| window.size() == (180, 120))
        .collect();
    assert_eq!(
        nested.len(),
        3,
        "one nested popup per window; the tree is {:?}",
        describe(&tree)
    );
    for (window, parent) in &nested {
        let parent = parent
            .as_ref()
            .unwrap_or_else(|| panic!("the nested popup at {:?} has no parent", window.offset()));
        assert!(
            parent.is_popup(),
            "the popup at {:?} has a toplevel parent, not a popup",
            window.offset()
        );
    }

    // The two ordinary popups per window are not lost to their nested one.
    let ordinary = popups
        .iter()
        .filter(|(window, _)| window.size() == (220, 140))
        .count();
    assert_eq!(
        ordinary,
        6,
        "two popups per window, all three windows: {:?}",
        describe(&tree)
    );

    let _ = std::fs::remove_dir_all(&runtime_dir);
}

/// The colours each window asked for, by caption. Printed before the window is shown,
/// so all three are known before the first picture is captured.
fn declare_gradients(
    server: &mut WaylandServer,
    heard: &mpsc::Receiver<String>,
) -> HashMap<String, (Rgb, Rgb)> {
    let mut declared = HashMap::new();
    let mut lines = Vec::new();
    let deadline = Instant::now() + DEADLINE;
    while declared.len() < 3 {
        match heard.recv_timeout(Duration::from_millis(10)) {
            Ok(line) => {
                lines.push(line.clone());
                if let Some((caption, from, to)) = gradient(&line) {
                    declared.insert(caption, (from, to));
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => server.step(Duration::from_millis(2)),
            Err(e) => panic!("the scene's output ended early: {e}; said {lines:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "the scene declared {} of 3 gradients within {DEADLINE:?}; said {lines:?}",
            declared.len()
        );
    }
    declared
}

/// Walk the session's tree, waiting for the scene to be fully placed.
fn wait_for_scene(
    server: &mut WaylandServer,
    declared: &HashMap<String, (Rgb, Rgb)>,
    heard: &mpsc::Receiver<String>,
) -> (Vec<Placed>, Vec<Placed>, Vec<Placed>) {
    let deadline = Instant::now() + DEADLINE;
    let mut lines = Vec::new();
    loop {
        server.step(Duration::from_millis(2));
        lines.extend(heard.try_iter());
        if let Some(root) = server.root_tree() {
            let mut tree = Vec::new();
            walk(&root, None, &mut tree);
            let toplevels: Vec<Placed> = tree
                .iter()
                .filter(|(window, _)| !window.is_popup())
                .cloned()
                .collect();
            let popups: Vec<Placed> = tree
                .iter()
                .filter(|(window, _)| window.is_popup())
                .cloned()
                .collect();
            if toplevels.len() >= 3 && popups.len() >= 9 {
                return (tree, toplevels, popups);
            }
            assert!(
                Instant::now() < deadline,
                "the scene was not placed within {DEADLINE:?}: {} toplevel(s), {} popup(s), \
                 declared {declared:?}; tree {:?}; said {lines:?}",
                toplevels.len(),
                popups.len(),
                describe(&tree)
            );
        } else {
            assert!(
                Instant::now() < deadline,
                "the client never committed a toplevel within {DEADLINE:?}; declared \
                 {declared:?}; said {lines:?}"
            );
        }
    }
}

fn walk(window: &Arc<Window>, parent: Option<Arc<Window>>, out: &mut Vec<Placed>) {
    out.push((Arc::clone(window), parent.clone()));
    for child in window.descendants() {
        walk(&child, Some(Arc::clone(window)), out);
    }
}

/// The last picture this window committed.
fn capture(server: &mut WaylandServer, window: &Arc<Window>) -> Frame {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime for the capture");
    let (taken, frame) = mpsc::channel();
    let window = Arc::clone(window);
    let for_capture = Arc::clone(&window);
    runtime.spawn(async move {
        let _ = taken.send(for_capture.capture().await);
    });
    let deadline = Instant::now() + DEADLINE;
    loop {
        match frame.recv_timeout(Duration::from_millis(2)) {
            Ok(frame) => return frame.expect("a committed picture to capture"),
            Err(mpsc::RecvTimeoutError::Timeout) => server.step(Duration::from_millis(2)),
            Err(e) => panic!("the capture did not answer: {e}"),
        }
        assert!(
            Instant::now() < deadline,
            "the window at {:?} committed no picture within {DEADLINE:?}",
            window.offset()
        );
    }
}

/// The top-left and bottom-right pixels of a captured picture, as RGB.
fn pixels(frame: &Frame, what: &str) -> (Rgb, Rgb) {
    let Frame::Pixels {
        pixels,
        width,
        height,
    } = frame
    else {
        panic!("{what} was captured as a dmabuf, not the shm pixels the scene draws into")
    };
    let at = |x: u32, y: u32| {
        let index = ((y * width + x) * 4) as usize;
        (pixels[index + 2], pixels[index + 1], pixels[index])
    };
    (
        at(2, 2),
        at(width.saturating_sub(3), height.saturating_sub(3)),
    )
}

/// What each window is, for a failure message: size, popup-or-toplevel, and whether
/// it hangs off a popup. `Window` has no `Debug`, and a tree of addresses says nothing.
fn describe(tree: &[Placed]) -> Vec<(u32, u32, bool, bool)> {
    tree.iter()
        .map(|(window, parent)| {
            let (width, height) = window.size();
            (
                width,
                height,
                window.is_popup(),
                parent.as_ref().is_some_and(|parent| parent.is_popup()),
            )
        })
        .collect()
}

fn parent_kind(parent: &Option<Arc<Window>>) -> &'static str {
    match parent {
        Some(window) if window.is_popup() => "a popup",
        Some(_) => "a toplevel",
        None => "nothing",
    }
}

fn near(a: Rgb, b: Rgb) -> bool {
    (i16::from(a.0) - i16::from(b.0)).abs() <= TOLERANCE
        && (i16::from(a.1) - i16::from(b.1)).abs() <= TOLERANCE
        && (i16::from(a.2) - i16::from(b.2)).abs() <= TOLERANCE
}

/// `GRADIENT <caption> <rrggbb> <rrggbb>`, as `slint-scene` prints it.
fn gradient(line: &str) -> Option<(String, Rgb, Rgb)> {
    let rest = line.strip_prefix("GRADIENT ")?;
    let mut parts = rest.split(' ');
    let caption = parts.next()?.to_owned();
    let from = hex(parts.next()?)?;
    let to = hex(parts.next()?)?;
    Some((caption, from, to))
}

fn hex(text: &str) -> Option<Rgb> {
    let value = u32::from_str_radix(text, 16).ok()?;
    Some((
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    ))
}
