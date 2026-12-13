//! A terminal's events, as W3C UI Events.
//!
//! Nothing here knows about windows, focus or stacking: this is the dialect
//! translation and nothing else. A terminal reports a key as a *character* plus a
//! modifier mask and a mouse as a *cell*; UI Events describes a key by the
//! *position* that produced it and a pointer by a pixel position. Turning one into
//! the other is the whole of this module, and it is a pure function of its input —
//! who the event then belongs to is the compositor's question.
//!
//! # The one thing a terminal cannot say
//!
//! A terminal has no notion of a key's position, so [`GLYPHS`] names the
//! position each character sits at on the standard PC-105 layout: the same
//! assumption the keymap a seat hands its clients already makes. That table is the
//! price of translating a character-oriented source into a position-oriented
//! vocabulary, and it is paid once here rather than once per backend.

use ui_events::keyboard::{
    Code, Key, KeyState, KeyboardEvent, Location, Modifiers as KeyModifiers, NamedKey,
};
use ui_events::pointer::{
    PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo, PointerScrollEvent,
    PointerState, PointerType, PointerUpdate,
};
use ui_events::ScrollDelta;

/// The pointer's identity, as every event from a terminal carries it.
///
/// A terminal has one pointer and no way to name it, so it is the primary one: the
/// id that means "the mouse" rather than "a touch contact".
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn pointer_info() -> PointerInfo {
    PointerInfo {
        pointer_id: Some(PointerId::PRIMARY),
        persistent_device_id: None,
        pointer_type: PointerType::Mouse,
    }
}

/// A terminal key, as a UI Events keyboard event.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn key(key: &termina::event::KeyEvent) -> KeyboardEvent {
    use termina::event::{KeyCode, KeyEventKind};

    let mut held = modifiers(key.modifiers);
    let (code, logical) = match key.code {
        KeyCode::Char(c) => match char_key(c) {
            Some((code, shifted)) => {
                // A shifted symbol arrives with no modifier: a terminal only infers
                // Shift from an uppercase character. Without it the position alone
                // types the unshifted glyph, so `!` would reach the window as `1`.
                if shifted {
                    held |= KeyModifiers::SHIFT;
                }
                (code, Key::Character(c.to_string().into()))
            }
            // A character with no position on this layout, which the seat then has
            // nothing to press. `Unidentified` is the protocol's own answer.
            None => (Code::Unidentified, Key::Character(c.to_string().into())),
        },
        KeyCode::Function(n) => match function_key(n) {
            Some((code, named)) => (code, Key::Named(named)),
            None => (Code::Unidentified, Key::Named(NamedKey::Unidentified)),
        },
        KeyCode::Modifier(modifier) => {
            let (code, named) = modifier_key(modifier);
            (code, Key::Named(named))
        }
        other => match named_key(other) {
            Some((code, named)) => (code, Key::Named(named)),
            None => (Code::Unidentified, Key::Named(NamedKey::Unidentified)),
        },
    };
    KeyboardEvent {
        state: match key.kind {
            KeyEventKind::Release => KeyState::Up,
            _ => KeyState::Down,
        },
        key: logical,
        code,
        location: Location::Standard,
        modifiers: held,
        repeat: matches!(key.kind, KeyEventKind::Repeat),
        is_composing: false,
    }
}

/// The position and name of a key that has no character of its own.
///
/// `None` is a key this vocabulary has no position for: the seat then has nothing to
/// press, which is a real answer rather than a name to invent.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn named_key(code: termina::event::KeyCode) -> Option<(Code, NamedKey)> {
    use termina::event::KeyCode;
    Some(match code {
        KeyCode::Enter => (Code::Enter, NamedKey::Enter),
        // A back-tab is the tab key with shift held, which `modifiers` already
        // says: there is one position, not two.
        KeyCode::Tab | KeyCode::BackTab => (Code::Tab, NamedKey::Tab),
        KeyCode::Backspace => (Code::Backspace, NamedKey::Backspace),
        KeyCode::Delete => (Code::Delete, NamedKey::Delete),
        KeyCode::Insert => (Code::Insert, NamedKey::Insert),
        KeyCode::Escape => (Code::Escape, NamedKey::Escape),
        KeyCode::Left => (Code::ArrowLeft, NamedKey::ArrowLeft),
        KeyCode::Right => (Code::ArrowRight, NamedKey::ArrowRight),
        KeyCode::Up => (Code::ArrowUp, NamedKey::ArrowUp),
        KeyCode::Down => (Code::ArrowDown, NamedKey::ArrowDown),
        KeyCode::Home => (Code::Home, NamedKey::Home),
        KeyCode::End => (Code::End, NamedKey::End),
        KeyCode::PageUp => (Code::PageUp, NamedKey::PageUp),
        KeyCode::PageDown => (Code::PageDown, NamedKey::PageDown),
        KeyCode::CapsLock => (Code::CapsLock, NamedKey::CapsLock),
        KeyCode::ScrollLock => (Code::ScrollLock, NamedKey::ScrollLock),
        KeyCode::NumLock => (Code::NumLock, NamedKey::NumLock),
        KeyCode::PrintScreen => (Code::PrintScreen, NamedKey::PrintScreen),
        KeyCode::Pause => (Code::Pause, NamedKey::Pause),
        // The application key beside the right Super, which UI Events calls the
        // context menu key.
        KeyCode::Menu => (Code::ContextMenu, NamedKey::ContextMenu),
        // Keypad-begin is the numeric keypad's centre key with NumLock off: the
        // position UI Events names `Numpad5`, and a `Clear` key.
        KeyCode::KeypadBegin => (Code::Numpad5, NamedKey::Clear),
        _ => return None,
    })
}

/// The position and name of a function key.
///
/// F25-F35 have no position on this keyboard, so they are reported as unidentified and
/// the seat drops them: naming one anyway would press the wrong key.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn function_key(n: u8) -> Option<(Code, NamedKey)> {
    Some(match n {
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
        _ => return None,
    })
}

/// The position and name of a modifier key, as an event of its own.
///
/// A modifier is a key position like any other, and the seat derives its modifier state
/// from the keys it has seen pressed — so a Shift that arrives as something else is a
/// Shift the window never learns.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn modifier_key(modifier: termina::event::ModifierKeyCode) -> (Code, NamedKey) {
    use termina::event::ModifierKeyCode as M;
    match modifier {
        M::LeftShift => (Code::ShiftLeft, NamedKey::Shift),
        M::RightShift => (Code::ShiftRight, NamedKey::Shift),
        M::LeftControl => (Code::ControlLeft, NamedKey::Control),
        M::RightControl => (Code::ControlRight, NamedKey::Control),
        M::LeftAlt => (Code::AltLeft, NamedKey::Alt),
        M::RightAlt => (Code::AltRight, NamedKey::Alt),
        // Super is the compositor's own shortcut modifier, so it is not one of the
        // keys a window is handed: pressing it here is a press the session has no
        // reason to forward, and the seat still derives its state from the mask.
        // Hyper, the ISO level shifts and the Meta key likewise have no position
        // this vocabulary sends, and no terminal has reported one.
        _ => (Code::Unidentified, NamedKey::Unidentified),
    }
}

/// A terminal mouse event, as a UI Events pointer event.
///
/// `at` is where the pointer is in the receiving window's own cells, which is the
/// caller's arithmetic, not this module's: a pane position and a window position
/// differ by the window's place in the stack, and only the compositor knows that.
///
/// The button a motion carries is read from the event: UI Events puts the pressed
/// buttons in the state rather than in the event, so a drag is a move whose state
/// still says a button is down.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn pointer(mouse: &termina::event::MouseEvent, at: (f64, f64)) -> Option<PointerEvent> {
    use termina::event::MouseEventKind;

    let mut state = PointerState {
        position: dpi::PhysicalPosition { x: at.0, y: at.1 },
        ..PointerState::default()
    };
    if let MouseEventKind::Drag(button) = mouse.kind {
        state.buttons.insert(button_of(button)?);
    }
    Some(match mouse.kind {
        MouseEventKind::Down(button) => PointerEvent::Down(PointerButtonEvent {
            button: button_of(button),
            pointer: pointer_info(),
            state,
        }),
        MouseEventKind::Up(button) => PointerEvent::Up(PointerButtonEvent {
            button: button_of(button),
            pointer: pointer_info(),
            state,
        }),
        MouseEventKind::Drag(_) | MouseEventKind::Moved => PointerEvent::Move(PointerUpdate {
            pointer: pointer_info(),
            current: state,
            coalesced: Vec::new(),
            predicted: Vec::new(),
        }),
        // A wheel reports lines, which is the unit a terminal's scroll already is:
        // one event is one step.
        MouseEventKind::ScrollUp => scroll(state, ScrollDelta::LineDelta(0.0, -1.0)),
        MouseEventKind::ScrollDown => scroll(state, ScrollDelta::LineDelta(0.0, 1.0)),
        MouseEventKind::ScrollLeft => scroll(state, ScrollDelta::LineDelta(-1.0, 0.0)),
        MouseEventKind::ScrollRight => scroll(state, ScrollDelta::LineDelta(1.0, 0.0)),
    })
}

#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn scroll(state: PointerState, delta: ScrollDelta) -> PointerEvent {
    PointerEvent::Scroll(PointerScrollEvent {
        pointer: pointer_info(),
        delta,
        state,
    })
}

/// Every glyph the standard PC-105 layout prints, at the position it sits at and whether
/// that position has to be shifted to print it.
///
/// A terminal reports the character it decoded and, except for an uppercase letter, says
/// nothing about the shift behind it. So the position and the shift are both read off
/// this table: without it `!` reaches the window as `1` from the same position. A
/// letter's row is its lowercase form, because the case is the shift.
const GLYPHS: &[(char, Code, bool)] = &[
    ('a', Code::KeyA, false),
    ('b', Code::KeyB, false),
    ('c', Code::KeyC, false),
    ('d', Code::KeyD, false),
    ('e', Code::KeyE, false),
    ('f', Code::KeyF, false),
    ('g', Code::KeyG, false),
    ('h', Code::KeyH, false),
    ('i', Code::KeyI, false),
    ('j', Code::KeyJ, false),
    ('k', Code::KeyK, false),
    ('l', Code::KeyL, false),
    ('m', Code::KeyM, false),
    ('n', Code::KeyN, false),
    ('o', Code::KeyO, false),
    ('p', Code::KeyP, false),
    ('q', Code::KeyQ, false),
    ('r', Code::KeyR, false),
    ('s', Code::KeyS, false),
    ('t', Code::KeyT, false),
    ('u', Code::KeyU, false),
    ('v', Code::KeyV, false),
    ('w', Code::KeyW, false),
    ('x', Code::KeyX, false),
    ('y', Code::KeyY, false),
    ('z', Code::KeyZ, false),
    ('1', Code::Digit1, false),
    ('2', Code::Digit2, false),
    ('3', Code::Digit3, false),
    ('4', Code::Digit4, false),
    ('5', Code::Digit5, false),
    ('6', Code::Digit6, false),
    ('7', Code::Digit7, false),
    ('8', Code::Digit8, false),
    ('9', Code::Digit9, false),
    ('0', Code::Digit0, false),
    ('!', Code::Digit1, true),
    ('@', Code::Digit2, true),
    ('#', Code::Digit3, true),
    ('$', Code::Digit4, true),
    ('%', Code::Digit5, true),
    ('^', Code::Digit6, true),
    ('&', Code::Digit7, true),
    ('*', Code::Digit8, true),
    ('(', Code::Digit9, true),
    (')', Code::Digit0, true),
    (',', Code::Comma, false),
    ('.', Code::Period, false),
    ('/', Code::Slash, false),
    (';', Code::Semicolon, false),
    ('\'', Code::Quote, false),
    ('[', Code::BracketLeft, false),
    (']', Code::BracketRight, false),
    ('\\', Code::Backslash, false),
    ('-', Code::Minus, false),
    ('=', Code::Equal, false),
    ('`', Code::Backquote, false),
    ('<', Code::Comma, true),
    ('>', Code::Period, true),
    ('?', Code::Slash, true),
    (':', Code::Semicolon, true),
    ('"', Code::Quote, true),
    ('{', Code::BracketLeft, true),
    ('}', Code::BracketRight, true),
    ('|', Code::Backslash, true),
    ('_', Code::Minus, true),
    ('+', Code::Equal, true),
    ('~', Code::Backquote, true),
    (' ', Code::Space, false),
];

/// The position a character sits at on the standard PC-105 layout, and whether that
/// position has to be shifted to print it.
///
/// A terminal does not report a position, so this is the layout assumed in exchange for
/// one. `None` is a character the layout does not print: no position to press, and the
/// seat has nothing to look up.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn char_key(c: char) -> Option<(Code, bool)> {
    let (_, code, shifted) = *GLYPHS
        .iter()
        .find(|(glyph, _, _)| *glyph == c.to_ascii_lowercase())?;
    Some((code, shifted || c.is_ascii_uppercase()))
}

/// A terminal's modifier mask, as UI Events names it.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn modifiers(modifiers: termina::event::Modifiers) -> KeyModifiers {
    let mut out = KeyModifiers::empty();
    if modifiers.contains(termina::event::Modifiers::SHIFT) {
        out |= KeyModifiers::SHIFT;
    }
    if modifiers.contains(termina::event::Modifiers::CONTROL) {
        out |= KeyModifiers::CONTROL;
    }
    if modifiers.contains(termina::event::Modifiers::ALT) {
        out |= KeyModifiers::ALT;
    }
    // A terminal's "super" is the Command/Windows key, which UI Events calls
    // Meta. The same key under a different name is the whole reason a shared
    // vocabulary is worth translating into.
    if modifiers.contains(termina::event::Modifiers::SUPER) {
        out |= KeyModifiers::META;
    }
    out
}

/// A terminal button, as UI Events names it.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn button_of(button: termina::event::MouseButton) -> Option<PointerButton> {
    use termina::event::MouseButton;
    Some(match button {
        MouseButton::Left => PointerButton::Primary,
        MouseButton::Middle => PointerButton::Auxiliary,
        MouseButton::Right => PointerButton::Secondary,
    })
}

/// The report in the pane's cells and in the window's pixels: the arithmetic is the pane's, shared
/// with the compositor and the windowing side so no two halves can disagree about a press.
pub use shared_utils::inputs::to_pixels;

#[cfg(test)]
#[path = "../../tests/unit/event_map.rs"]
mod event_map;
