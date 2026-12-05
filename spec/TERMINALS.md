# TERMINALS — the terminal × muxer matrix

Status: not built. Nothing here is written; this is what was learned asking
whether it can be, and the split that makes it affordable.

## Question

Does tuigui behave on the terminals and multiplexers users actually run — the
key release, the pixel mouse, the graphics escapes, the alt-screen crossing —
or only on the four this machine has?

Nine combinations that matter: `foot`, `kitty`, `ghostty` (plus `rio`) by
`tmux`, `zellij`, `herdr`.

## What was checked

- **`@microsoft/tui-test`** (the Playwright of TUIs) cannot answer this. Its
  backends are fixed — `alacritty` by default, plus `ghostty`, `rio`,
  `xtermjs` — and it emulates the terminal itself; it never launches `kitty`
  and cannot attach to a terminal you point it at. Running a muxer inside it
  tests muxer × *its* emulator, not the user's terminal.
- **termlens** (the suite's own harness) models mouse tracking modes and screen
  state, not the 1006/1016 encodings or the kitty flags, so it cannot observe
  the requests that are the point.
- **Driving a muxer from its CLI is not the same test.** `tmux send-keys`,
  `zellij action write`, `herdr pane send-text` write straight into the inner
  pty, so the outer terminal's encoder never runs. That covers output and
  resize; it cannot cover key releases or pixel mouse, which is what the
  matrix is for.

## Shape

Two layers, because the two questions have different costs.

**Cheap and hermetic — output fidelity.** The muxer's own CLI injects input;
the app reports what it drew. A per-frame signature emitted to a Unix socket is
the assertion; a screenshot is not, because a frame lasts one refresh and
polling the compositor misses most of them. This covers rendering, resize, the
alternate-screen crossing, and mouse *tracking* state, across every
terminal × muxer pair, with no window to open.

**One narrow test — input encoding.** The real terminal in a headless
compositor (`sway` or `weston --backend=headless`), synthetic keys at the
window (`ydotool` needs uinput and root; `wtype` types text only, no mouse),
and the assertion is the bytes tuigui received: `ESC[119;1:3u` for a release,
`ESC[<…M` in pixels for the mouse. This is the automated form of the probe that
found both bugs — `stty raw -echo; printf '\033[>15u'; timeout 10 head -c 64 |
xxd` — and it is the only layer that can fail for the reasons the matrix
exists.

Cost: an adapter per terminal (kitty has remote control; ghostty has none) and
one per muxer, about half a day per pair for the first, free after. The input
test is roughly a week once, then every terminal reuses it.

## Open questions

- `zellij` speaks only 1000/1002/1003/1006/1015 — no 1016 — so pixel mouse is
  not expected there; the row should say "falls back", not "fails".
- `herdr pane send-text` sends a press with no release, so it is already
  disqualified as evidence for the release test even in the cheap layer.
- Where the frame signature lives: tuigui's tracing already emits one line per
  draw; whether that becomes the socket, or a `--dbg-` switch exists for it,
  is the decision to make first.
