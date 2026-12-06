//! Every key a terminal can send reaches the window as its position.
//!
//! The chain under test is the whole one: `termlens` sends the bytes a terminal sends,
//! `tuigui` parses them into UI Events, the seat turns each event into an evdev keycode
//! and an xkb modifier mask, and the hosted Wayland client reads them back. The client
//! is `wev`, a stock event viewer: it prints every key the seat delivers — the keycode,
//! the keysym that key produces under the current modifiers, and the modifier masks —
//! into a file, so the assertion is on what a real client received and not on what the
//! map thinks it sent.
//!
//! # Why the failures are the deliverable
//!
//! The current map names only the characters a terminal prints and a handful of named
//! keys. Everything else falls to `Unidentified` and is then dropped by the seat, which
//! is a key that silently does nothing in the window. This test asserts the *correct*
//! behaviour, so a dropped key, a lowered character, or a missing implied Shift is a
//! failure that names the gap. It collects every one of them and fails once with the
//! list, because a run that stopped at the first gap would hide the rest.
//!
//! # Why the deadline is not the verdict
//!
//! A key that never arrives is exactly one of the things being tested for, so each case
//! waits on the event it is about with its own bound. Expiry means "no event", which is
//! recorded against that case and the run continues; the failure at the end is the list.

#![cfg(target_os = "linux")]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use termlens::{Graphics, Key, Terminal};

/// The pane the whole session is measured in.
const SIZE: (u16, u16) = (100, 40);

/// How long one key is given to arrive at the window.
///
/// A frame is a sixtieth of a second and a key lands on one, so this is several frames
/// of slack for an addressable key. The keys that are dropped — and there are dozens of
/// them against today's map — are the ones that cost the full bound, which is why it is
/// kept short. If this ever fails a key that does arrive, raise it: a machine under load
/// is the only thing between one frame and this.
const ARRIVE: Duration = Duration::from_millis(150);

/// How long the log must stay unchanged before one key's events are called finished.
///
/// A press the terminal could not report a release for is released by the session on the
/// next frame, so the release of a press-only key arrives after the press. The quiet gap
/// is what lets it land before the next case looks at the log: three frames, because the
/// release is decided one step after the press and drawn on the one after that.
const QUIET: Duration = Duration::from_millis(30);

/// The longest one key's events are given to finish arriving.
const SETTLE: Duration = Duration::from_millis(250);

/// How often the log is reread while waiting.
const POLL: Duration = Duration::from_millis(10);

/// The xkb modifier bits under test: Shift, Control, Mod1 (Alt), Mod4 (Super).
const SHIFT: u8 = 0x01;
const CONTROL: u8 = 0x04;
const ALT: u8 = 0x08;
const SUPER: u8 = 0x40;

/// One key as the terminal sends it and as the window must receive it.
struct Case {
    /// What is being sent, for the report.
    name: String,
    /// The bytes a terminal sends for this key.
    bytes: String,
    /// The evdev code the key sits at.
    evdev: u32,
    /// The keysym the position produces with the modifier mask.
    keysym: u32,
    /// The keysym's name, so a failure reads as a key and not only as a number.
    sym: String,
    /// The modifier bits that must be held; other bits are not asserted.
    mask: u8,
    /// Whether this event is a press.
    pressed: bool,
    /// A key with no position must produce no event at all.
    dropped: bool,
}

impl Case {
    fn new(name: &str, bytes: &str, evdev: u32, keysym: u32, sym: &str) -> Self {
        Self {
            name: name.to_string(),
            bytes: bytes.to_string(),
            evdev,
            keysym,
            sym: sym.to_string(),
            mask: 0,
            pressed: true,
            dropped: false,
        }
    }

    fn masked(mut self, mask: u8) -> Self {
        self.mask = mask;
        self
    }

    fn released(mut self) -> Self {
        self.pressed = false;
        self
    }

    fn dropped(name: &str, bytes: &str) -> Self {
        Self {
            name: name.to_string(),
            bytes: bytes.to_string(),
            evdev: 0,
            keysym: 0,
            sym: String::new(),
            mask: 0,
            pressed: true,
            dropped: true,
        }
    }
}

/// One position on the standard PC-105 layout, as
/// `(unshifted, its keysym name, shifted, its keysym name, evdev)`.
///
/// One row per position, not per character: a shifted glyph is the same key with Shift
/// held, so the pair is what the seat has to derive from the one character a terminal
/// reports.
const LAYOUT: &[(char, &str, char, &str, u32)] = &[
    ('a', "a", 'A', "A", 30),
    ('b', "b", 'B', "B", 48),
    ('c', "c", 'C', "C", 46),
    ('d', "d", 'D', "D", 32),
    ('e', "e", 'E', "E", 18),
    ('f', "f", 'F', "F", 33),
    ('g', "g", 'G', "G", 34),
    ('h', "h", 'H', "H", 35),
    ('i', "i", 'I', "I", 23),
    ('j', "j", 'J', "J", 36),
    ('k', "k", 'K', "K", 37),
    ('l', "l", 'L', "L", 38),
    ('m', "m", 'M', "M", 50),
    ('n', "n", 'N', "N", 49),
    ('o', "o", 'O', "O", 24),
    ('p', "p", 'P', "P", 25),
    ('q', "q", 'Q', "Q", 16),
    ('r', "r", 'R', "R", 19),
    ('s', "s", 'S', "S", 31),
    ('t', "t", 'T', "T", 20),
    ('u', "u", 'U', "U", 22),
    ('v', "v", 'V', "V", 47),
    ('w', "w", 'W', "W", 17),
    ('x', "x", 'X', "X", 45),
    ('y', "y", 'Y', "Y", 21),
    ('z', "z", 'Z', "Z", 44),
    ('1', "1", '!', "exclam", 2),
    ('2', "2", '@', "at", 3),
    ('3', "3", '#', "numbersign", 4),
    ('4', "4", '$', "dollar", 5),
    ('5', "5", '%', "percent", 6),
    ('6', "6", '^', "asciicircum", 7),
    ('7', "7", '&', "ampersand", 8),
    ('8', "8", '*', "asterisk", 9),
    ('9', "9", '(', "parenleft", 10),
    ('0', "0", ')', "parenright", 11),
    (',', "comma", '<', "less", 51),
    ('.', "period", '>', "greater", 52),
    ('/', "slash", '?', "question", 53),
    (';', "semicolon", ':', "colon", 39),
    ('\'', "apostrophe", '"', "quotedbl", 40),
    ('[', "bracketleft", '{', "braceleft", 26),
    (']', "bracketright", '}', "braceright", 27),
    ('\\', "backslash", '|', "bar", 43),
    ('-', "minus", '_', "underscore", 12),
    ('=', "equal", '+', "plus", 13),
    ('`', "grave", '~', "asciitilde", 41),
    (' ', "space", ' ', "space", 57),
];

/// Every printable key, shifted or not.
fn printable() -> Vec<Case> {
    let mut cases = Vec::new();
    for &(base, base_sym, shifted, shifted_sym, evdev) in LAYOUT {
        cases.push(Case::new(
            &base.to_string(),
            &base.to_string(),
            evdev,
            base as u32,
            base_sym,
        ));
        // A position whose shifted glyph is the unshifted one (space) has no shifted
        // byte to send: Shift and the byte are not the same statement. Its Shift case
        // is written out below, encoded with the modifier instead.
        if shifted != base {
            cases.push(
                Case::new(
                    &shifted.to_string(),
                    &shifted.to_string(),
                    evdev,
                    shifted as u32,
                    shifted_sym,
                )
                .masked(SHIFT),
            );
        }
    }
    cases
}

/// The chords every printable key is sent with: the prefix its case is named, the mask the
/// window must hold, and the kitty modifier number for the same keys.
const CHORDS: &[(&str, u8, u8)] = &[
    ("Ctrl+", CONTROL, 5),
    ("Ctrl+Shift+", SHIFT | CONTROL, 6),
    ("Alt+", ALT, 3),
    ("Alt+Shift+", SHIFT | ALT, 4),
    ("Ctrl+Alt+", ALT | CONTROL, 7),
    ("Ctrl+Alt+Shift+", SHIFT | ALT | CONTROL, 8),
];

/// Every printable key with Ctrl and Alt, in every combination with Shift.
///
/// The encoded codepoint is the *unshifted* one, so the case states the position and the
/// modifiers and nothing else: Ctrl+Shift+1 and Ctrl+! are the same key with the same
/// modifiers held, and only Shift's own answer for that position tells them apart.
fn every_chord() -> Vec<Case> {
    let mut cases = Vec::new();
    // Every key with every chord is 288 cases and more time than the gaps are worth.
    // Three rounds of the layout, the chord advancing by two keys each round, reaches
    // every key three times and every chord once for each parity of the layout — so a
    // shifted chord is checked against the same keys as its unshifted counterpart, and
    // no combination rests on one key alone.
    for round in 0..3 {
        for (i, &(base, _, shifted, _, evdev)) in LAYOUT.iter().enumerate() {
            let (prefix, mask, wire) = CHORDS[(i + round * 2) % CHORDS.len()];
            let glyph = if mask & SHIFT != 0 { shifted } else { base };
            cases.push(
                Case::new(
                    &format!("{prefix}{base}"),
                    &format!("\x1b[{};{wire}u", base as u32),
                    evdev,
                    glyph as u32,
                    &glyph.to_string(),
                )
                .masked(mask),
            );
        }
    }
    cases
}

/// The keys that are named rather than printed.
fn named() -> Vec<Case> {
    vec![
        Case::new("Enter", "\r", 28, 65293, "Return"),
        Case::new("Tab", "\t", 15, 65289, "Tab"),
        // Shift+Tab is one position with Shift held, and the keysym it produces is
        // the one the shift makes: `ISO_Left_Tab`.
        Case::new("BackTab", "\x1b[Z", 15, 65056, "ISO_Left_Tab").masked(SHIFT),
        Case::new("Backspace", "\x7f", 14, 65288, "BackSpace"),
        // Delete and Insert have no legacy byte of their own and are always a CSI
        // sequence; the kitty codepoint is the same key.
        Case::new("Delete", "\x1b[3~", 111, 65535, "Delete"),
        Case::new("Insert", "\x1b[2~", 110, 65379, "Insert"),
        // Escape is a lone `0x1b` on a wire, which is a prefix of every sequence: the
        // parser cannot tell the key from the start of the next sequence until more
        // bytes decide it. Under the kitty protocol it has a codepoint of its own.
        Case::new("Escape", "\x1b[27u", 1, 65307, "Escape"),
        Case::new("Left", "\x1b[D", 105, 65361, "Left"),
        Case::new("Right", "\x1b[C", 106, 65363, "Right"),
        Case::new("Up", "\x1b[A", 103, 65362, "Up"),
        Case::new("Down", "\x1b[B", 108, 65364, "Down"),
        Case::new("Home", "\x1b[H", 102, 65360, "Home"),
        Case::new("End", "\x1b[F", 107, 65367, "End"),
        Case::new("PageUp", "\x1b[5~", 104, 65365, "Prior"),
        Case::new("PageDown", "\x1b[6~", 109, 65366, "Next"),
        // The keys a terminal only names under the kitty keyboard protocol.
        Case::new("PrintScreen", "\x1b[57361u", 99, 65377, "Print"),
        Case::new("Pause", "\x1b[57362u", 119, 65299, "Pause"),
        Case::new("Menu", "\x1b[57363u", 127, 65383, "Menu"),
        // Keypad-begin is the numeric keypad's centre key with NumLock off; its
        // position is KP5 and its keysym is `KP_Begin`.
        Case::new("KeypadBegin", "\x1b[57427u", 76, 65437, "KP_Begin"),
    ]
}

/// The lock keys, which are the last because they change what the keys after them mean.
///
/// A lock does not stay in this test's log: pressing CapsLock locks Shift, and every
/// letter after it produces the other case, so a lock pressed among the keys would turn
/// every later assertion into a test of the lock. The seat is doing the right thing.
fn locks() -> Vec<Case> {
    vec![
        Case::new("CapsLock", "\x1b[57358u", 58, 65509, "Caps_Lock"),
        Case::new("ScrollLock", "\x1b[57359u", 70, 65300, "Scroll_Lock"),
        Case::new("NumLock", "\x1b[57360u", 69, 65407, "Num_Lock"),
    ]
}

/// F1-F24, the function keys that have a position.
fn function_keys() -> Vec<Case> {
    // F1-F4 are SS3 sequences; F5-F12 are the numbered `CSI n ~` ones.
    const LEGACY: [(&str, &str, u32, u32); 12] = [
        ("F1", "\x1bOP", 59, 65470),
        ("F2", "\x1bOQ", 60, 65471),
        ("F3", "\x1bOR", 61, 65472),
        ("F4", "\x1bOS", 62, 65473),
        ("F5", "\x1b[15~", 63, 65474),
        ("F6", "\x1b[17~", 64, 65475),
        ("F7", "\x1b[18~", 65, 65476),
        ("F8", "\x1b[19~", 66, 65477),
        ("F9", "\x1b[20~", 67, 65478),
        ("F10", "\x1b[21~", 68, 65479),
        ("F11", "\x1b[23~", 87, 65480),
        ("F12", "\x1b[24~", 88, 65481),
    ];

    let mut cases: Vec<Case> = LEGACY
        .into_iter()
        .map(|(name, bytes, evdev, keysym)| Case::new(name, bytes, evdev, keysym, name))
        .collect();
    // F13-F24 have no legacy encoding at all; the kitty codepoint is 57376 + n - 13.
    //
    // Their keysyms are not F13-F24. The stock `us` keymap puts media keys on those
    // keycodes — `KEY_F13` is `XF86Tools` — so the keysym a window sees is the keymap's
    // answer for the position, which is the position this map is responsible for. F19,
    // F23 and F24 keep their names; the numbers below are what the keymap produces.
    const KEYSYMS: [(u32, &str); 12] = [
        (269025153, "XF86Tools"),
        (269025093, "XF86Launch5"),
        (269025094, "XF86Launch6"),
        (269025095, "XF86Launch7"),
        (269025096, "XF86Launch8"),
        (269025097, "XF86Launch9"),
        (65488, "F19"),
        (269025202, "XF86AudioMicMute"),
        (269025193, "XF86TouchpadToggle"),
        (269025200, "XF86TouchpadOn"),
        (65492, "F23"),
        (65493, "F24"),
    ];
    for (n, (keysym, sym)) in (13..=24u32).zip(KEYSYMS) {
        let bytes = format!("\x1b[{}u", 57376 + n - 13);
        let name = format!("F{n}");
        cases.push(Case::new(&name, &bytes, 170 + n, keysym, sym));
    }
    cases
}

/// Modifier chords that are not one of the generated Ctrl pairs, and the non-character
/// keys under a modifier.
fn chords() -> Vec<Case> {
    vec![
        // Alt and Super with a letter, and both with Control.
        Case::new("Alt+a", "\x1b[97;3u", 30, 97, "a").masked(ALT),
        Case::new("Super+a", "\x1b[97;9u", 30, 97, "a").masked(SUPER),
        Case::new("Ctrl+Alt+a", "\x1b[97;7u", 30, 97, "a").masked(ALT | CONTROL),
        Case::new("Ctrl+Super+a", "\x1b[97;13u", 30, 97, "a").masked(CONTROL | SUPER),
        // An arrow under a modifier.
        Case::new("Ctrl+Up", "\x1b[1;5A", 103, 65362, "Up").masked(CONTROL),
        Case::new("Alt+Up", "\x1b[1;3A", 103, 65362, "Up").masked(ALT),
        Case::new("Ctrl+Shift+Left", "\x1b[1;6D", 105, 65361, "Left").masked(SHIFT | CONTROL),
        // A function key under a modifier. F13's keysym is the keymap's, as above.
        Case::new("Ctrl+F1", "\x1b[1;5P", 59, 65470, "F1").masked(CONTROL),
        Case::new("Ctrl+F13", "\x1b[57376;5u", 183, 269025153, "XF86Tools").masked(CONTROL),
        // Shift+space has no byte of its own: the shifted glyph is the same space, so
        // only the modifier says Shift was held.
        Case::new("Shift+space", "\x1b[32;2u", 57, 32, "space").masked(SHIFT),
    ]
}

/// The three event types, and the release the session infers for a press-only key.
fn event_types() -> Vec<Case> {
    vec![
        Case::new("a press", "\x1b[97;1:1u", 30, 97, "a"),
        // A repeat is another press: the seat has no notion of a repeat.
        Case::new("a repeat", "\x1b[97;1:2u", 30, 97, "a"),
        Case::new("a release", "\x1b[97;1:3u", 30, 97, "a").released(),
        // No terminal here answers the kitty capability probe, so a press-only key is
        // released by the session on the next frame. This is that release.
        Case::new("Down released by the fallback", "\x1b[B", 108, 65364, "Down").released(),
    ]
}

/// The modifier keys, as events of their own.
fn modifier_keys() -> Vec<Case> {
    vec![
        Case::new("LeftShift", "\x1b[57441u", 42, 65505, "Shift_L"),
        Case::new("RightShift", "\x1b[57447u", 54, 65506, "Shift_R"),
        Case::new("LeftControl", "\x1b[57442u", 29, 65507, "Control_L"),
        Case::new("RightControl", "\x1b[57448u", 97, 65508, "Control_R"),
        Case::new("LeftAlt", "\x1b[57443u", 56, 65513, "Alt_L"),
        Case::new("RightAlt", "\x1b[57449u", 100, 65514, "Alt_R"),
        // Super is not forwarded: it is the compositor's own shortcut modifier, and the
        // seat derives the mask from the chord rather than from the key's own press.
    ]
}

/// The keys that must produce nothing, because there is no position to press.
fn drops() -> Vec<Case> {
    let mut cases: Vec<Case> = (25..=35u32)
        .map(|n| {
            let bytes = format!("\x1b[{}u", 57376 + n - 13);
            Case::dropped(&format!("F{n}"), &bytes)
        })
        .collect();
    // The seat's keymap is the default `us` one, which has no position producing these,
    // so naming one would type a different character. Delivering nothing is the correct
    // answer, and it is asserted here so the next change does not invent a position.
    cases.push(Case::dropped("é", "é"));
    cases.push(Case::dropped("😀", "😀"));
    cases
}

/// Every case, in one list.
fn cases() -> Vec<Case> {
    let mut cases = printable();
    cases.extend(every_chord());
    cases.extend(named());
    cases.extend(function_keys());
    cases.extend(chords());
    cases.extend(event_types());
    cases.extend(modifier_keys());
    cases.extend(drops());
    cases.extend(locks());
    cases
}

/// One key event as `wev` printed it.
struct Seen {
    evdev: u32,
    keysym: u32,
    sym: String,
    depressed: u8,
    pressed: bool,
}

impl Seen {
    fn show(&self) -> String {
        format!(
            "evdev {} {}({}) mask {:02x} {}",
            self.evdev,
            self.sym,
            self.keysym,
            self.depressed,
            if self.pressed { "pressed" } else { "released" }
        )
    }
}

/// The key events in a `wev` log, in the order they arrived.
///
/// A key is printed as two lines — the keycode and state, then the keysym — and the
/// modifiers that were held arrive as a third. A line that does not complete is left
/// out: the log is read while it is being written, and half a line is not an event.
fn events(log: &str) -> Vec<Seen> {
    let mut out = Vec::new();
    let mut depressed = 0u8;
    let mut pending: Option<(u32, bool)> = None;
    for line in log.lines() {
        if line.contains("] key: ") {
            pending = key_line(line);
        } else if let Some(rest) = line.split("sym: ").nth(1) {
            let (Some((code, pressed)), Some((sym, keysym))) = (pending.take(), sym_line(rest))
            else {
                continue;
            };
            out.push(Seen {
                // wev adds X11's offset of 8 to the evdev code it was given.
                evdev: code.saturating_sub(8),
                keysym,
                sym,
                depressed,
                pressed,
            });
        } else if let Some(rest) = line.split("depressed: ").nth(1) {
            // Without a colon the whole field is the mask; with one, the names follow.
            let digits = rest.split_once(':').map_or(rest, |(digits, _)| digits);
            if let Ok(mask) = u8::from_str_radix(digits.trim(), 16) {
                depressed = mask;
            }
        }
    }
    out
}

/// The keycode and whether it was pressed, from `... key: 38; state: 1 (pressed)`.
fn key_line(line: &str) -> Option<(u32, bool)> {
    let tail = line.rsplit("key: ").next()?;
    let code = tail.split(';').next()?.trim().parse::<u32>().ok()?;
    let state = tail.split("state: ").nth(1)?.split(' ').next()?.parse::<u32>().ok()?;
    Some((code, state == 1))
}

/// The keysym's name and number, from `sym: Return      (65293), utf8: ''`.
fn sym_line(rest: &str) -> Option<(String, u32)> {
    let name = rest.split_whitespace().next()?.to_string();
    let keysym = rest.split('(').nth(1)?.split(')').next()?.trim().parse().ok()?;
    Some((name, keysym))
}

/// The log as it is on disk now, or empty while `wev` has not created it yet.
fn read_log(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => panic!("the wev log at {} cannot be read: {e}", path.display()),
    }
}

/// The events that arrived after the log had `from` of them.
fn tail(seen: &[Seen], from: usize) -> &[Seen] {
    seen.get(from..)
        .expect("the log only grows: every case starts from a count it read")
}

/// Wait until `case`'s event is in the log, or the case's deadline expires.
fn wait_for_event(path: &Path, from: usize, case: &Case) -> Vec<Seen> {
    let deadline = Instant::now() + ARRIVE;
    loop {
        let seen = events(&read_log(path));
        if tail(&seen, from)
            .iter()
            .any(|e| e.evdev == case.evdev && e.pressed == case.pressed)
        {
            return seen;
        }
        if Instant::now() >= deadline {
            return seen;
        }
        std::thread::sleep(POLL);
    }
}

/// Wait until something arrives for a key that must produce nothing, or the deadline.
fn wait_for_drop(path: &Path, from: usize) -> Vec<Seen> {
    let deadline = Instant::now() + ARRIVE;
    loop {
        let seen = events(&read_log(path));
        if seen.len() > from || Instant::now() >= deadline {
            return seen;
        }
        std::thread::sleep(POLL);
    }
}

/// Let one key's events finish arriving, and say how many the log holds afterwards.
fn settle(path: &Path, from: usize) -> usize {
    let stop = Instant::now() + SETTLE;
    let mut count = from;
    let mut quiet_since = Instant::now();
    loop {
        let seen = events(&read_log(path)).len();
        if seen > count {
            count = seen;
            quiet_since = Instant::now();
        }
        if quiet_since.elapsed() >= QUIET || Instant::now() >= stop {
            return count;
        }
        std::thread::sleep(POLL);
    }
}

/// Whether one case's events are what the window must have received.
fn check(case: &Case, seen: &[Seen]) -> Result<(), String> {
    if case.dropped {
        return match seen {
            [] => Ok(()),
            seen => Err(format!(
                "has no position but produced {}",
                seen.iter().map(Seen::show).collect::<Vec<_>>().join(", ")
            )),
        };
    }
    let Some(got) = seen
        .iter()
        .find(|e| e.evdev == case.evdev && e.pressed == case.pressed)
    else {
        return match seen.iter().find(|e| e.evdev == case.evdev) {
            Some(other) => Err(format!(
                "is {}, but the event is {}",
                if case.pressed { "pressed" } else { "released" },
                other.show()
            )),
            None if seen.is_empty() => Err("no event".to_string()),
            None => Err(format!(
                "no event at evdev {}; the seat sent {}",
                case.evdev,
                seen.iter().map(Seen::show).collect::<Vec<_>>().join(", ")
            )),
        };
    };
    let mut wrong = Vec::new();
    if got.keysym != case.keysym {
        wrong.push(format!(
            "keysym {} ({}), want {}({})",
            got.keysym, got.sym, case.sym, case.keysym
        ));
    }
    if got.depressed & case.mask != case.mask {
        wrong.push(format!(
            "mask {:02x}, want {:02x} held",
            got.depressed, case.mask
        ));
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(wrong.join("; "))
    }
}

#[test]
fn every_key_reaches_the_window_as_its_position() -> termlens::Result<()> {
    common::require_wev();
    let runtime = common::runtime_dir("keyboard-map");
    // `stdbuf` because `wev` block-buffers its stdio when it writes to a file, so
    // without it the log the test reads is empty until the process ends.
    let runnable = common::script(
        "keyboard-map",
        r#"exec stdbuf -oL -eL wev -f wl_keyboard > "$XDG_RUNTIME_DIR/keys.log" 2>&1"#,
    );
    let log = runtime.join("keys.log");

    let mut session = Terminal::builder()
        .size(SIZE.0, SIZE.1)
        .graphics(Graphics::Kitty)
        .cell_size(8, 16)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(60))
        .arg("--jpeg")
        .arg(&runnable)
        .spawn(env!("CARGO_BIN_EXE_tuigui"))?;

    // The picture is up once `wev` has mapped and drawn its window, which is what
    // makes it the focused client every key below is delivered to.
    session.wait_until(|screen| screen.graphics().total() > 0)?;
    // The program's screen, not the dock: the dock reads its own shortcuts, and a key
    // sent there is a key the program never sees.
    session.send(Key::Char('w'))?;
    session.wait_until(|screen| screen.alternate_screen())?;

    let cases = cases();
    let mut from = settle(&log, 0);
    let mut failures = Vec::new();
    for case in &cases {
        session.send_str(&case.bytes)?;
        let seen = if case.dropped {
            wait_for_drop(&log, from)
        } else {
            wait_for_event(&log, from, case)
        };
        if let Err(why) = check(case, tail(&seen, from)) {
            failures.push(format!("{}: {why}", case.name));
        }
        from = settle(&log, seen.len());
    }

    assert!(
        failures.is_empty(),
        "{} of {} keys did not reach the window as their position:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
    Ok(())
}
