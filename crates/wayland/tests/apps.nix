# Stock desktop programs the Wayland compatibility test runs in the headless
# session. `compat.rs` next to this file names the same binaries in its
# generated cases; this file is what puts them in the `wayland-compat-test`
# dev shell.
{ pkgs }:
[
  # Native Wayland clients: shm and EGL/dmabuf demo surfaces.
  pkgs.weston # weston-flower, weston-smoke, weston-presentation-shm
  pkgs.foot
  pkgs.kitty
  # X11-only clients: they fail until XWayland is wired up, which is what the
  # test says while it is not.
  pkgs.xeyes
  pkgs.mesa-demos # glxgears
]
