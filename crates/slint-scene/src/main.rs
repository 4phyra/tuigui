//! A client that opens windows, subwindows, popups and nested popups without input.
//!
//! The compositing test spawns this and only reads the session: everything here is
//! automatic, which is what makes the test a fact about the compositor rather than
//! about a person clicking. Each window's gradient is random and printed as
//! `GRADIENT <caption> <from> <to>` (hex `rrggbb`), so the test can check the picture
//! the compositor captured against the colour the program asked for.
//!
//! Slint's winit backend is what makes a `PopupWindow` a native `xdg_popup`, and winit
//! asks for a popup grab only when it holds an input serial — so a kiosk client that
//! nobody clicks still gets its popups mapped.

use std::time::Duration;

slint::include_modules!();

/// How long the whole scene stays up before it closes itself. Opening ends at two
/// seconds; the rest is time to look at it. The test finishes well before this, and the
/// timer is also the safety net that keeps a failed test from leaving a client behind.
const CLOSE_AFTER: Duration = Duration::from_secs(8);
/// How long each step of the teardown holds before the next one. One step per popup and
/// per window, so the reverse order is visible instead of every unmap landing at once.
const STEP: Duration = Duration::from_millis(250);

use rand::Rng;

/// The scene's colours: each window paints `from` at its top-left and `to` at its
/// bottom-right, and the pair is printed so the test can compare pixels to it.
fn paint(window: &SceneWindow, rng: &mut impl Rng, caption: &str) -> ((u8, u8, u8), (u8, u8, u8)) {
    let from = (
        rng.random_range(0x40u8..=0x9f),
        rng.random_range(0x40u8..=0x9f),
        rng.random_range(0x40u8..=0x9f),
    );
    // Far enough from `from` that a two-colour gradient is unmistakable in the pixels.
    let to = (
        from.0.wrapping_add(0x60),
        from.1.wrapping_add(0x60),
        from.2.wrapping_add(0x60),
    );
    window.set_tint_from(slint::Color::from_rgb_u8(from.0, from.1, from.2));
    window.set_tint_to(slint::Color::from_rgb_u8(to.0, to.1, to.2));
    window.set_caption(caption.into());
    println!(
        "GRADIENT {caption} {:02x}{:02x}{:02x} {:02x}{:02x}{:02x}",
        from.0, from.1, from.2, to.0, to.1, to.2
    );
    (from, to)
}

fn main() {
    // The session removes these from a launched program's environment so a host
    // display cannot leak in, so the choices belong here, after launch.
    std::env::set_var("SLINT_BACKEND", "winit");
    // The compositor's capture reads shm, and the software renderer is the one that
    // draws into it; say so rather than leaving the choice to a default.
    std::env::set_var("SLINT_RENDERER", "software");

    let mut rng = rand::rng();

    let main = SceneWindow::new().expect("the main window");
    paint(&main, &mut rng, "main");
    main.show().expect("the main window shows");

    let sub1 = SceneWindow::new().expect("the first subwindow");
    paint(&sub1, &mut rng, "sub-1");
    let sub2 = SceneWindow::new().expect("the second subwindow");
    paint(&sub2, &mut rng, "sub-2");

    let mut timers = Vec::new();

    // The subwindows arrive after the main one, so the compositor admits a root and then
    // the toplevels beside it rather than a race between three first commits.
    {
        let timer = slint::Timer::default();
        let (sub1, sub2) = (sub1.clone_strong(), sub2.clone_strong());
        timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(500),
            move || {
                sub1.show().expect("the first subwindow shows");
                sub2.show().expect("the second subwindow shows");
            },
        );
        timers.push(timer);
    }

    // Each window's popups: two for every window, after the windows are up. A popup is
    // mapped by the compositor without a grab when the client holds no input serial, so
    // nothing has to click first; that is what makes this scene work in kiosk mode.
    {
        let timer = slint::Timer::default();
        let (main, sub1, sub2) = (
            main.clone_strong(),
            sub1.clone_strong(),
            sub2.clone_strong(),
        );
        timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(1500),
            move || {
                println!("SHOW popups {}", main.get_caption());
                println!("SHOW popups {}", sub1.get_caption());
                println!("SHOW popups {}", sub2.get_caption());
                main.invoke_open_popups();
                sub1.invoke_open_popups();
                sub2.invoke_open_popups();
            },
        );
        timers.push(timer);
    }

    // Close everything in the reverse of the order it opened: each window's popups (B,
    // which takes the popup nested in it down first, then A), then the subwindows and
    // last the main window. Every step is its own timer, because closing them all in one
    // callback puts every unmap on the wire in the same turn and the compositor sees one
    // instant close instead of an order.
    {
        /// Run `action` once, `delay` from now.
        fn later(
            timers: &mut Vec<slint::Timer>,
            delay: Duration,
            action: impl FnMut() + 'static,
        ) {
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::SingleShot, delay, action);
            timers.push(timer);
        }

        let mut delay = CLOSE_AFTER;
        for window in [&sub2, &sub1, &main] {
            let b = window.clone_strong();
            later(&mut timers, delay, move || {
                println!("CLOSE popup B {}", b.get_caption());
                b.invoke_close_popup_b();
            });
            delay += STEP;

            let a = window.clone_strong();
            later(&mut timers, delay, move || {
                println!("CLOSE popup A {}", a.get_caption());
                a.invoke_close_popup_a();
            });
            delay += STEP;
        }
        for window in [&sub2, &sub1, &main] {
            let closing = window.clone_strong();
            later(&mut timers, delay, move || {
                println!("CLOSE window {}", closing.get_caption());
                closing.hide().expect("a window closes");
            });
            delay += STEP;
        }
        later(&mut timers, delay, || {
            slint::quit_event_loop().expect("the event loop is running")
        });
    }

    slint::run_event_loop().expect("the Slint event loop runs");
    // Kept until the loop ends: dropping a `Timer` stops it.
    drop(timers);
}
