//! A report is one number pair in one of two units, and the pane converts by what it asked for.

use super::*;
use shared_utils::inputs::to_position;
use termina::event::{Modifiers, MouseButton, MouseEvent, MouseEventKind};

/// The pixel mode is one fact for the process, so the tests that set it take turns.
static MODE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A terminal of 80x24 cells, each 10x20 pixels.
fn winsize() -> rustix::termios::Winsize {
    rustix::termios::Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 800,
        ws_ypixel: 480,
    }
}

fn report(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Moved,
        column,
        row,
        modifiers: Modifiers::empty(),
    }
}

/// A cell report is the position it names, with nothing to divide.
#[test]
fn a_cell_report_is_the_position_it_names() {
    let _mode = MODE.lock().unwrap_or_else(|e| e.into_inner());
    shared_utils::inputs::set_pixel_reports(false);

    let at = to_position(report(9, 4), winsize());

    assert_eq!((at.x, at.y), (9, 4));
}

/// A pixel report names the cell it fell in.
#[test]
fn a_pixel_report_becomes_the_cell_it_fell_in() {
    let _mode = MODE.lock().unwrap_or_else(|e| e.into_inner());
    shared_utils::inputs::set_pixel_reports(true);
    // 10x20 pixels a cell: 105 is the eleventh cell across, 45 the third row down.
    let at = to_position(report(105, 45), winsize());
    shared_utils::inputs::set_pixel_reports(false);

    assert_eq!((at.x, at.y), (10, 2));
}

/// A cell report is counted in pixels, a cell at a time, and keeps what it was made of.
#[test]
fn a_cell_report_becomes_pixels() {
    let _mode = MODE.lock().unwrap_or_else(|e| e.into_inner());
    shared_utils::inputs::set_pixel_reports(false);
    let pressed = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        modifiers: Modifiers::SHIFT,
        ..report(2, 2)
    };

    let pixels = to_pixels(pressed, winsize());

    // One cell down-right while the cell-report offset is being shifted back.
    assert_eq!((pixels.column, pixels.row), (30, 60));
    assert_eq!(pixels.kind, pressed.kind);
    assert_eq!(pixels.modifiers, pressed.modifiers);
}

/// The keyboard protocol's release type is a release, not another press.
///
/// The bytes are what a terminal sends for a printed key with event types reported:
/// `CSI 106;1:3u` is `j` released. The parser is the only thing that can say so, so a parser
/// that read it as a press would leave every key held forever.
#[test]
fn a_key_release_is_read_as_a_release() {
    let mut parser = termina::Parser::default();
    parser.parse(b"\x1b[106;1:3u", true);
    let event = parser.pop().expect("a whole sequence was fed");
    let termina::Event::Key(key) = event else {
        panic!("the sequence is a key event: {event:?}");
    };
    assert_eq!(key.code, termina::event::KeyCode::Char('j'));
    assert_eq!(key.kind, termina::event::KeyEventKind::Release);
}

/// One row of the key map: what the terminal reports, and what the window must be told.
struct Row {
    input: termina::event::KeyEvent,
    code: Code,
    key: Key,
    modifiers: KeyModifiers,
}

/// The row a terminal report must produce.
fn row(input: termina::event::KeyEvent, code: Code, key: Key, modifiers: KeyModifiers) -> Row {
    Row {
        input,
        code,
        key,
        modifiers,
    }
}

/// The rows for the printable keys: letters, digits, punctuation, space.
///
/// A shifted key is the same position with Shift held, and the character it produces is
/// the shifted one — so `!` is `Digit1` + Shift, not a key of its own. That implied
/// Shift is part of the expectation: without it the window receives `1`.
fn printable() -> Vec<Row> {
    use termina::event::{KeyCode, Modifiers as M};

    const LETTERS: [(char, Code); 26] = [
        ('a', Code::KeyA),
        ('b', Code::KeyB),
        ('c', Code::KeyC),
        ('d', Code::KeyD),
        ('e', Code::KeyE),
        ('f', Code::KeyF),
        ('g', Code::KeyG),
        ('h', Code::KeyH),
        ('i', Code::KeyI),
        ('j', Code::KeyJ),
        ('k', Code::KeyK),
        ('l', Code::KeyL),
        ('m', Code::KeyM),
        ('n', Code::KeyN),
        ('o', Code::KeyO),
        ('p', Code::KeyP),
        ('q', Code::KeyQ),
        ('r', Code::KeyR),
        ('s', Code::KeyS),
        ('t', Code::KeyT),
        ('u', Code::KeyU),
        ('v', Code::KeyV),
        ('w', Code::KeyW),
        ('x', Code::KeyX),
        ('y', Code::KeyY),
        ('z', Code::KeyZ),
    ];
    const DIGITS: [(char, Code); 10] = [
        ('1', Code::Digit1),
        ('2', Code::Digit2),
        ('3', Code::Digit3),
        ('4', Code::Digit4),
        ('5', Code::Digit5),
        ('6', Code::Digit6),
        ('7', Code::Digit7),
        ('8', Code::Digit8),
        ('9', Code::Digit9),
        ('0', Code::Digit0),
    ];
    const SHIFTED_DIGITS: [(char, Code); 10] = [
        ('!', Code::Digit1),
        ('@', Code::Digit2),
        ('#', Code::Digit3),
        ('$', Code::Digit4),
        ('%', Code::Digit5),
        ('^', Code::Digit6),
        ('&', Code::Digit7),
        ('*', Code::Digit8),
        ('(', Code::Digit9),
        (')', Code::Digit0),
    ];
    const PUNCTUATION: [(char, Code); 11] = [
        (',', Code::Comma),
        ('.', Code::Period),
        ('/', Code::Slash),
        (';', Code::Semicolon),
        ('\'', Code::Quote),
        ('[', Code::BracketLeft),
        (']', Code::BracketRight),
        ('\\', Code::Backslash),
        ('-', Code::Minus),
        ('=', Code::Equal),
        ('`', Code::Backquote),
    ];
    const SHIFTED_PUNCTUATION: [(char, Code); 11] = [
        ('<', Code::Comma),
        ('>', Code::Period),
        ('?', Code::Slash),
        (':', Code::Semicolon),
        ('"', Code::Quote),
        ('{', Code::BracketLeft),
        ('}', Code::BracketRight),
        ('|', Code::Backslash),
        ('_', Code::Minus),
        ('+', Code::Equal),
        ('~', Code::Backquote),
    ];

    let mut rows = Vec::new();
    for (lower, code) in LETTERS {
        let upper = lower.to_ascii_uppercase();
        rows.push(row(
            KeyCode::Char(lower).into(),
            code,
            Key::Character(lower.to_string().into()),
            KeyModifiers::empty(),
        ));
        // A terminal reports the character it decoded, so a shifted letter arrives
        // already uppercase with Shift in the mask. Lowercasing it here is what makes
        // the window see `a` for `A`.
        rows.push(row(
            termina::event::KeyEvent::new(KeyCode::Char(upper), M::SHIFT),
            code,
            Key::Character(upper.to_string().into()),
            KeyModifiers::SHIFT,
        ));
    }
    for (c, code) in DIGITS {
        rows.push(row(
            KeyCode::Char(c).into(),
            code,
            Key::Character(c.to_string().into()),
            KeyModifiers::empty(),
        ));
    }
    // A shifted symbol arrives with no Shift in the mask: a terminal only infers one
    // from an uppercase character. The position and the Shift both have to be derived
    // from the character, or the window receives `1` for `!`.
    for (c, code) in SHIFTED_DIGITS {
        rows.push(row(
            KeyCode::Char(c).into(),
            code,
            Key::Character(c.to_string().into()),
            KeyModifiers::SHIFT,
        ));
    }
    for (c, code) in PUNCTUATION {
        rows.push(row(
            KeyCode::Char(c).into(),
            code,
            Key::Character(c.to_string().into()),
            KeyModifiers::empty(),
        ));
    }
    for (c, code) in SHIFTED_PUNCTUATION {
        rows.push(row(
            KeyCode::Char(c).into(),
            code,
            Key::Character(c.to_string().into()),
            KeyModifiers::SHIFT,
        ));
    }
    rows.push(row(
        KeyCode::Char(' ').into(),
        Code::Space,
        Key::Character(" ".into()),
        KeyModifiers::empty(),
    ));
    rows
}

/// The rows for the keys that have a name but no character.
fn named() -> Vec<Row> {
    use termina::event::{KeyCode, Modifiers as M};

    const NAMED: [(KeyCode, Code, NamedKey); 20] = [
        (KeyCode::Enter, Code::Enter, NamedKey::Enter),
        (KeyCode::Tab, Code::Tab, NamedKey::Tab),
        (KeyCode::Backspace, Code::Backspace, NamedKey::Backspace),
        (KeyCode::Delete, Code::Delete, NamedKey::Delete),
        (KeyCode::Insert, Code::Insert, NamedKey::Insert),
        (KeyCode::Escape, Code::Escape, NamedKey::Escape),
        (KeyCode::Left, Code::ArrowLeft, NamedKey::ArrowLeft),
        (KeyCode::Right, Code::ArrowRight, NamedKey::ArrowRight),
        (KeyCode::Up, Code::ArrowUp, NamedKey::ArrowUp),
        (KeyCode::Down, Code::ArrowDown, NamedKey::ArrowDown),
        (KeyCode::Home, Code::Home, NamedKey::Home),
        (KeyCode::End, Code::End, NamedKey::End),
        (KeyCode::PageUp, Code::PageUp, NamedKey::PageUp),
        (KeyCode::PageDown, Code::PageDown, NamedKey::PageDown),
        (KeyCode::CapsLock, Code::CapsLock, NamedKey::CapsLock),
        (KeyCode::ScrollLock, Code::ScrollLock, NamedKey::ScrollLock),
        (KeyCode::NumLock, Code::NumLock, NamedKey::NumLock),
        (
            KeyCode::PrintScreen,
            Code::PrintScreen,
            NamedKey::PrintScreen,
        ),
        (KeyCode::Pause, Code::Pause, NamedKey::Pause),
        // The menu key is the one the `Menu` key on a PC-105 keyboard is: the
        // application/context-menu key beside the right Super, not a menu bar key.
        (KeyCode::Menu, Code::ContextMenu, NamedKey::ContextMenu),
    ];

    let mut rows: Vec<Row> = NAMED
        .into_iter()
        .map(|(input, code, key)| row(input.into(), code, Key::Named(key), KeyModifiers::empty()))
        .collect();
    // Back-tab is Tab with Shift, and the seat derives what the shift produces.
    rows.push(row(
        termina::event::KeyEvent::new(KeyCode::BackTab, M::SHIFT),
        Code::Tab,
        Key::Named(NamedKey::Tab),
        KeyModifiers::SHIFT,
    ));
    // Keypad-begin is the numeric keypad's centre key with NumLock off. It has no
    // character of its own, and UI Events names the position `Numpad5` and the key
    // `Clear`.
    rows.push(row(
        KeyCode::KeypadBegin.into(),
        Code::Numpad5,
        Key::Named(NamedKey::Clear),
        KeyModifiers::empty(),
    ));
    rows
}

/// The rows for F1-F24, the function keys that have a position on a PC-105 keyboard.
fn function_keys() -> Vec<Row> {
    use termina::event::KeyCode;

    /// F1-F24 by number. Written out because neither enum can be counted into.
    fn f(n: u8) -> (Code, NamedKey) {
        match n {
            1 => (Code::F1, NamedKey::F1),
            2 => (Code::F2, NamedKey::F2),
            3 => (Code::F3, NamedKey::F3),
            4 => (Code::F4, NamedKey::F4),
            5 => (Code::F5, NamedKey::F5),
            6 => (Code::F6, NamedKey::F6),
            7 => (Code::F7, NamedKey::F7),
            8 => (Code::F8, NamedKey::F8),
            9 => (Code::F9, NamedKey::F9),
            10 => (Code::F10, NamedKey::F10),
            11 => (Code::F11, NamedKey::F11),
            12 => (Code::F12, NamedKey::F12),
            13 => (Code::F13, NamedKey::F13),
            14 => (Code::F14, NamedKey::F14),
            15 => (Code::F15, NamedKey::F15),
            16 => (Code::F16, NamedKey::F16),
            17 => (Code::F17, NamedKey::F17),
            18 => (Code::F18, NamedKey::F18),
            19 => (Code::F19, NamedKey::F19),
            20 => (Code::F20, NamedKey::F20),
            21 => (Code::F21, NamedKey::F21),
            22 => (Code::F22, NamedKey::F22),
            23 => (Code::F23, NamedKey::F23),
            24 => (Code::F24, NamedKey::F24),
            // F25-F35 have no evdev position on this keyboard, so they are dropped
            // rather than mapped: that is a separate, deliberate gap, asserted at the
            // window in `tests/keyboard-map.rs`.
            _ => panic!("F{n} has no position"),
        }
    }

    (1..=24)
        .map(|n| {
            let (code, key) = f(n);
            row(
                KeyCode::Function(n).into(),
                code,
                Key::Named(key),
                KeyModifiers::empty(),
            )
        })
        .collect()
}

/// The rows for the modifier keys, as events of their own.
///
/// A modifier is a key position like any other, and the window's seat derives its
/// modifier state from the keys it has seen pressed — so a Shift press that arrives as
/// `Unidentified` is a Shift the window never learns.
fn modifier_keys() -> Vec<Row> {
    use termina::event::{KeyCode, ModifierKeyCode as M};

    const KEYS: [(M, Code, NamedKey); 6] = [
        (M::LeftShift, Code::ShiftLeft, NamedKey::Shift),
        (M::RightShift, Code::ShiftRight, NamedKey::Shift),
        (M::LeftControl, Code::ControlLeft, NamedKey::Control),
        (M::RightControl, Code::ControlRight, NamedKey::Control),
        (M::LeftAlt, Code::AltLeft, NamedKey::Alt),
        (M::RightAlt, Code::AltRight, NamedKey::Alt),
    ];

    KEYS.into_iter()
        .map(|(key, code, named)| {
            row(
                KeyCode::Modifier(key).into(),
                code,
                Key::Named(named),
                KeyModifiers::empty(),
            )
        })
        .collect()
}

/// Every key a terminal can send, checked against the position the window must be told.
///
/// The table is the complete list, not a sample: a key missing from the map is a key the
/// window never sees, and the only way to find one is to ask for all of them. Every
/// mismatch is collected and reported together, because a run that stops at the first
/// gap hides the rest.
#[test]
fn keyboard_map_names_every_key_position() {
    let mut rows = printable();
    rows.extend(named());
    rows.extend(function_keys());
    rows.extend(modifier_keys());

    let mut mismatches = Vec::new();
    for expected in &rows {
        let got = key(&expected.input);
        let mut wrong = Vec::new();
        if got.code != expected.code {
            wrong.push(format!("code {:?}, want {:?}", got.code, expected.code));
        }
        if got.key != expected.key {
            wrong.push(format!("key {:?}, want {:?}", got.key, expected.key));
        }
        if got.modifiers != expected.modifiers {
            wrong.push(format!(
                "modifiers {:?}, want {:?}",
                got.modifiers, expected.modifiers
            ));
        }
        if !wrong.is_empty() {
            mismatches.push(format!("{:?}: {}", expected.input, wrong.join("; ")));
        }
    }

    assert!(
        mismatches.is_empty(),
        "{} of {} keys do not reach the window as their position:\n{}",
        mismatches.len(),
        rows.len(),
        mismatches.join("\n")
    );
}

/// A character with no position on the standard PC-105 layout is dropped, on purpose.
///
/// The seat's keymap is the default `us` one, which has no key producing `é` or an emoji,
/// so there is no position to press. Naming one anyway would type a different character,
/// which is worse than delivering nothing: the assertion is on the position being
/// `Unidentified`, which the seat then refuses to send.
#[test]
fn keyboard_map_has_no_position_for_a_character_outside_the_layout() {
    for c in ['é', '😀'] {
        let got = key(&termina::event::KeyEvent::new(
            termina::event::KeyCode::Char(c),
            termina::event::Modifiers::NONE,
        ));
        assert_eq!(got.code, Code::Unidentified, "{c:?} has a position");
        assert_eq!(got.key, Key::Character(c.to_string().into()));
    }
}
