//! A client that opens windows, subwindows, popups and nested popups without input.
//!
//! The compositing test spawns this and only reads the session: everything here is
//! automatic, which is what makes the test a fact about the compositor rather than
//! about a person clicking. Each window's gradient is random and printed as
//! `GRADIENT <caption> <from> <to>` (hex `rrggbb`), so the test can check the picture
//! the compositor captured against the colour the program asked for.
//!
//! Qt is the backend and not winit: winit renders a popup inside its parent surface,
//! so the compositor would never see an `xdg_popup`.

use std::time::Duration;

slint::include_modules!();

/// How long the whole scene stays up before it closes itself. Opening ends at two
/// seconds; the rest is time to look at it. The test finishes well before this, and the
/// timer is also the safety net that keeps a failed test from leaving a client behind.
const CLOSE_AFTER: Duration = Duration::from_secs(8);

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

    // The nested popups, shown from a popup that is already up.
    {
        let timer = slint::Timer::default();
        let (main, sub1, sub2) = (
            main.clone_strong(),
            sub1.clone_strong(),
            sub2.clone_strong(),
        );
        timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(2000),
            move || {
                println!("SHOW nested {}", main.get_caption());
                println!("SHOW nested {}", sub1.get_caption());
                println!("SHOW nested {}", sub2.get_caption());
                main.invoke_open_nested();
                sub1.invoke_open_nested();
                sub2.invoke_open_nested();
            },
        );
        timers.push(timer);
    }

    // Close everything, in the order it was opened: each window's popups, then the main
    // window, then the two subwindows. The popups go first while their parents are still
    // up, so the compositor sees an ordered teardown rather than a window vanishing under
    // its menus.
    {
        let timer = slint::Timer::default();
        let (main, sub1, sub2) = (
            main.clone_strong(),
            sub1.clone_strong(),
            sub2.clone_strong(),
        );
        timer.start(slint::TimerMode::SingleShot, CLOSE_AFTER, move || {
            for window in [&main, &sub1, &sub2] {
                println!("CLOSE popups {}", window.get_caption());
                window.invoke_close_popups();
            }
            for window in [&main, &sub1, &sub2] {
                println!("CLOSE window {}", window.get_caption());
                window.hide().expect("a window closes");
            }
            slint::quit_event_loop().expect("the event loop is running")
        });
        timers.push(timer);
    }

    slint::run_event_loop().expect("the Slint event loop runs");
    // Kept until the loop ends: dropping a `Timer` stops it.
    drop(timers);
}
