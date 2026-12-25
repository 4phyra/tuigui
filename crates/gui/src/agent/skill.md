---
name: tuigui-gui-agent
description: Drive a running tuigui gui! client from outside its pane — capture frames as PNG, click, type, send keys, and exit over local IPC.
---

# Driving a `gui!` client

The server wraps the multiplexer from the outside (`tui! herdr`, `tui! tmux`), so
the pane you are in is already inside a served session:

```
server (tui!)  ← outside the muxer, started by the human
  └─ muxer (herdr/tmux)
       └─ pane
            └─ gui! <program>      # the client; its pid names the socket
                 └─ <program>      # the app
```

Do **not** run `tui!` yourself: that would put a second server inside the pane.
You only open a new pane/tab and run the client in it.

## 1. Start the client in a new pane

```
herdr:  herdr pane split --current --direction right --no-focus
        herdr pane run <pane> "gui! <program>"
tmux:   tmux split-window -d "gui! <program>"
zellij: zellij run -- gui! <program>
```

If no server wraps the muxer, a human starts it as `tui! herdr` (or the
equivalent) outside; you never start `tui!` in your own session.

## 2. Take its pid

The pane's foreground pid is the client:

```
herdr: herdr pane process-info <pane>
tmux:  tmux display -p '#{pane_pid}'
```

That pid is `--proc`. Do not use `$!`: the shell's job pid is not the client.

## 3. Wait for the first frame

Retry until a capture succeeds; the window may not exist yet.

```
gui! --agent --proc <pid> capture
```

It writes `$TMPDIR/tuigui-<pid>.png` (`--out PATH` for elsewhere) and prints the
absolute path.

## 4. Verbs

```
gui! --agent --proc <pid> capture [--out PATH]         # PNG + path
gui! --agent --proc <pid> click left   [X:Y]           # move, press, release
gui! --agent --proc <pid> click right  [X:Y]           # the other button
gui! --agent --proc <pid> click middle [X:Y]           # the wheel button
gui! --agent --proc <pid> type  "Hello World"         # text, one key per char
gui! --agent --proc <pid> key   "Escape"              # one key, named as UI Events names it
gui! --agent --proc <pid> exit                       # ask the root window to close
```

Exit 0 means the pane took the call; errors go to stderr with exit 1. A place is written
`X:Y` as **percentages of the picture**, `0:0` the top left and `100:100` the bottom right, so
nothing here needs to know the window's size. Without a place, a click lands in the middle of
the window.

## 5. Reading the pane

Text and logs on the terminal are the multiplexer's job: read them with the
muxer's own capture. Mouse and keyboard input for the app must come through
this channel.

## Limits

- The root window only; popups and child windows are not published.
- Shared-memory captures and linear dmabufs; a tiled dmabuf fails with an
  explicit error rather than a wrong picture.
- Input is real: clicks and keys land in the app as if typed.
- Coordinates are cell-precise when the terminal does not report pixel mouse.
