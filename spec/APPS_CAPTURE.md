# APPS_CAPTURE — one test per program, from one list

Status: designed and written once, then stashed (`git stash list`, "wip: apps
capture tests"). The shape is settled; it needs a run on a machine with the
dev shell, because the expected outcomes of the EGL and X11 rows have not been
observed yet.

## Why

The compositor's capture is the first place a new program goes wrong, and it
has gone wrong before: an EGL client is captured as a dmabuf, and the
shm-only path reads black. Every one of those has to be found by hand today,
by putting the program into a session and looking at the pane.

So: put a program into a session and look at the capture, with no terminal, no
codec, and no client of ours in between. One test per program, so a run says
which programs the session captures and which it does not.

## Shape

`crates/wayland/capture.toml` is the list, and the single source of truth:

```toml
[apps]
foot = "foot"
kitty = "kitty"
weston = ["weston-terminal", "weston-flower"]

[x11]
xeyes = "xeyes"
mesa-demos = "glxgears"
```

A key is a nixpkgs attribute; a value is the binary that attribute installs, or
a list of them. `[apps]` are Wayland clients, `[x11]` are X11 clients, routed
through the session's XWayland.

Two readers, one file:

- `crates/wayland/build.rs` turns every binary into a `#[test]` in
  `tests/apps_capture.rs` (a test function cannot be made at run time, so it is
  generated into `OUT_DIR` and `include!`d). A malformed line panics naming the
  line: a list that silently drops an app is the drift this file prevents.
- `flake.nix` takes the keys as the packages that put those binaries on `PATH`
  (`captureApps` in the dev shell). A program the suite has a test for is a
  program the shell installs, and neither list can drift.

Each test runs the same three steps the existing `tests/dmabuf.rs` and
`tests/gpu_dmabuf.rs` run: `WaylandServer::new`, `spawn`, then `step` until
`root_tree()` has a window, then `window.capture()` on a runtime thread while
the main thread keeps stepping. The client's own words are drained into a
buffer for the failure message.

## The assertion

Noisiness, and nothing else. The picture is flat — one colour over every pixel
— or it is not. A flat capture is what a failed capture looks like: the wrong
buffer, the wrong stride, an EGL client read as shm, a window that drew
nothing. A real program draws more than one colour. That one comparison needs
no per-program expectation to maintain, which is why the list stays a list of
names.

`wire::Frame::Pixels` is the only variant a colour can be read from.
`wire::Frame::Dmabuf` is the client's GPU buffer, handed on without a readback,
so the test cannot judge it without a GPU read; those rows fail with that said
out loud rather than passing on a look at nothing.

## Open questions

- Should a dmabuf row be a pass? It is the correct capture for an EGL client,
  but "correct" here means the protocol round trip, not the picture. Reading it
  needs the encoder's own path (`gpu_dmabuf.rs`, gated on `TUIGUI_GPU_TESTS`).
- `xeyes` and `glxgears` are unverified: COMP.md says XWayland is wired up and
  unexercised, and these are the first tests that would say which it is.
- Programs that need arguments cannot be listed yet — `spawn` takes a path. A
  wrapper script in `PATH` is the workaround; a table with `args` would be the
  change to the session.
