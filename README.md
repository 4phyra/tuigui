<picture>
  <source media="(max-width: 600px)" srcset="assets/banner-mobile.png">
  <img src="assets/banner.png" alt="tuigui" width="100%">
</picture>

https://github.com/user-attachments/assets/1760b6aa-c868-426d-85b9-d6fa5b1213e3

<p align="center">
  <a href="https://github.com/4phyra/tuigui"><img src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2F4phyra%2Ftuigui%2Fmaster%2F.github%2Ftokei.json" alt="Rust lines of code"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-EUPL--1.2-blue.svg" alt="License: EUPL-1.2"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-1.88%2B-orange.svg" alt="Rust: 1.88+"></a>
</p>

> [!WARNING]
> **tuigui is very early work in progress.** Not every app or
> terminal/multiplexer combination works yet, many things are not ready, and
> overall breaking changes are expected. macOS support is planned.

**Real GUI apps, right in your terminal.** Run them locally or remotely, in a
terminal multiplexer or bare, with efficient streaming near 60fps, without
manual port forwarding or complicated setup. Works on Linux, and soon on macOS.

## Features

- [x] **Interact with the real app.** Keyboard, pointer, and scroll input go
  straight to the running application.
- [x] **Pixel-accurate rendering and input.** Real pixels on screen, and real
  pixel coordinates for the mouse.
- [x] **Real windows.** Additional windows and popups stay separate, with their
  own position and stacking order.
- [x] **Local or remote.** Run apps on this machine or a headless remote host
  over SSH, with no manual port forwarding.
- [x] **Peer-to-peer connections (over [iroh](https://www.iroh.computer/)).**
  Direct paths when possible for the best available connection quality.
- [x] **Works in terminal multiplexers, even in ones without kitty graphics.** <sup>*</sup>
- [x] **AV1 coding.** Hardware-accelerated and temporally compressed, so the
  stream is very bandwidth-efficient.
- [x] **Event-driven.** Zero CPU load while idle.
- [x] **Minimal codebase.** Just under 15k lines of code, excluding tests.
- [ ] **Native desktop integration.** Webcam, ports, sound, and clipboard
  forwarding.
- [ ] **Agent-driven apps.** Let your agent launch an app, see its screen, and
  navigate its interface.

<sup>*</sup> Tested with herdr, zellij, tmux and [luvus](https://luvus.dev). In principle should work in any multiplexer - [open an issue](https://github.com/4phyra/tuigui/issues) if yours doesn't.

## Quickstart

### 1. Install

```sh
nix profile add github:4phyra/tuigui
```

Or run either half without installing it:

```sh
nix run github:4phyra/tuigui#tui -- PROGRAM
nix run github:4phyra/tuigui#gui -- PROGRAM
```

### 2. Run an app locally

In a kitty-capable terminal:

```sh
tui! gui! <app>
```

### 3. Run inside a terminal multiplexer

Start the multiplexer under `tui!`:

```sh
tui! <muxer>
```

Then, inside the pane:

```sh
gui! <app>
```

### 4. Run over SSH

On a remote host with `gui!` installed, start the SSH session locally:

```sh
tui! ssh host
```

Then, in the remote shell:

```sh
gui! <app>
```

## How it works

Local session:

```text
app ⇄ gui! ⇄ unix socket ⇄ tui! ⇄ terminal
```

Remote session:

```text
app ⇄ gui! ⇄ p2p/QUIC ⇄ tui! ⇄ terminal
     remote host          local host
```

Pixels travel toward the terminal; keyboard and pointer input travel toward the
application. `gui!` runs the program in a private headless display.
`tui!` owns the terminal and paints the windows through the kitty graphics
protocol.

SSH starts the remote client; frames travel over `p2p`, not through the SSH
connection. The p2p transport uses iroh's relay and discovery services and tries
to establish a direct path.

## Development

The dev shell carries the toolchain and system libraries:

```sh
nix develop
just tui <command>   # the server, built from the working tree
just gui <program>   # the client
just test            # nextest; changed screens wait for `just test-review`
```

## Thanks

Built on excellent crates:

<p>
  <a href="https://github.com/tokio-rs/tokio"><img src="https://img.shields.io/badge/tokio-async%20runtime-2b2b2b?logo=tokio&logoColor=white" alt="tokio: async runtime"></a>
  <a href="https://github.com/ratatui/ratatui"><img src="https://img.shields.io/badge/ratatui-widgets%20and%20layout-b5c2c8?logo=ratatui&logoColor=2b2b2b" alt="ratatui: widgets and layout"></a>
  <a href="https://github.com/Smithay/smithay"><img src="https://img.shields.io/badge/smithay-Wayland%20compositor-a78bfa" alt="smithay: the Wayland compositor"></a>
  <a href="https://github.com/crossterm-rs/crossterm"><img src="https://img.shields.io/badge/crossterm-terminal%20I%2FO-4fc3f7" alt="crossterm: terminal I/O"></a>
  <a href="https://github.com/helix-editor/termina"><img src="https://img.shields.io/badge/termina-input%20parsing-f472b6" alt="termina: input parsing"></a>
  <a href="https://github.com/doy/vt100-rust"><img src="https://img.shields.io/badge/vt100-terminal%20emulation-34d399" alt="vt100: terminal emulation"></a>
  <a href="https://github.com/dfrankland/keycode"><img src="https://img.shields.io/badge/keycode-physical%20key%20codes-fbbf24" alt="keycode: physical key codes"></a>
  <a href="https://github.com/n0-computer/iroh"><img src="https://img.shields.io/badge/iroh-QUIC%20transport-22d3ee" alt="iroh: QUIC transport"></a>
  <a href="https://github.com/tokio-rs/prost"><img src="https://img.shields.io/badge/prost-protobuf%20message%20format-f87171" alt="prost: protobuf message format"></a>
  <a href="https://github.com/zesterer/flume"><img src="https://img.shields.io/badge/flume-channels-a3e635" alt="flume: channels"></a>
  <a href="https://github.com/bytecodealliance/rustix"><img src="https://img.shields.io/badge/rustix-system%20calls-dea584?logo=rust&logoColor=white" alt="rustix: system calls"></a>
</p>

## License

EUPL-1.2. See [LICENSE](LICENSE).

The AV1 codec is royalty-free under the Alliance for Open Media Patent License
1.0; its text ships in
[docs/licenses/AV1-PATENT-LICENSE](docs/licenses/AV1-PATENT-LICENSE).

## AI disclosure

This project relies heavily on the work of LLMs. Most of the code is reviewed by
a human, and the authors aim for high code quality and taste.

The authors neither depend on nor support proprietary models. Only open-weight
models are used.
