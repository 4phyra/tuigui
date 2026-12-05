//! Neither side of a streaming session grows while the stream runs.
//!
//! Every frame carries a decoded picture through the codec and out to the terminal, and
//! every path that keeps one — the codec's buffers, the transmit future a window holds, the
//! request that can put a hidden picture back, the capture buffer on the client side — is a
//! place where a frame can be forgotten instead of freed. A leak there is invisible until
//! the session has run long enough to matter, and then shows as a pane that eats the machine.
//!
//! Only a real session can show it: `weston-flower` drawing forever, through the
//! compositor, the codec and the terminal, for a minute. A dmabuf client on purpose — foot
//! draws through `wl_shm`, and the capture and encode path a dmabuf client travels is the one
//! under the new GPU encoder. Both halves are measured, because
//! each one owns a different half of the frame: the server decodes and transmits, the client
//! captures and encodes, and a leak in either is the session growing. Resident sets are
//! sampled across that minute, after a warm-up in which the allocator does what it normally
//! does at the start of a stream. What is asserted is the growth after the warm-up, not the
//! startup itself — and the pictures still arriving, because a session that never draws has
//! nothing to leak and would pass a growth check by staying quiet.

#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use termlens::{Graphics, Terminal};

/// The pane the whole session is measured in.
const SIZE: (u16, u16) = (100, 40);

/// How long the stream runs before the first sample is taken.
///
/// The codec allocates its state, the encoder its lookahead, the compositor its buffers and
/// the terminal the images it was sent; none of that is a leak. Measured from the first
/// picture on, not from spawn, because the session's own startup is what this excludes.
const WARMUP: Duration = Duration::from_secs(10);

/// How long the two processes are measured after the warm-up.
const MEASURE: Duration = Duration::from_secs(60);

/// How often the resident sets are read.
const EVERY: Duration = Duration::from_millis(500);

/// MiB any one process may gain over the measurement window.
///
/// A frame of this pane is ~1.5 MB decoded; a leak of even one buffer every few frames is
/// hundreds of MiB across the minute, so the bound is far above allocator noise and far
/// below the failure this exists for.
const MAX_GROWTH_MIB: u64 = 24;

/// How many descriptors any one process may gain over the measurement window.
///
/// A dmabuf is a kernel object: a captured buffer that is never released is a descriptor
/// that never closes, and the resident set shows none of it. A steady session moves a
/// handful of descriptors around; a leak of one per frame is hundreds across the minute.
const MAX_FD_GROWTH: usize = 8;

/// One process's footprint: what it holds and what it keeps open.
#[derive(Clone, Copy, Default)]
struct Meter {
    /// Resident set, in KiB.
    rss_kib: u64,
    /// Open descriptors.
    fds: usize,
    /// Descriptors that name a dma-buf object — the capture buffers a leak hides in.
    dmabufs: usize,
}

impl Meter {
    /// This process's footprint, or `None` when it is gone.
    fn of(pid: u32) -> Option<Self> {
        let table = fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        let mut meter = Meter {
            rss_kib: rss_kib(pid)?,
            ..Meter::default()
        };
        for fd in table.flatten() {
            meter.fds += 1;
            let target = fs::read_link(fd.path());
            if target.is_ok_and(|target| target.to_string_lossy().contains("dmabuf")) {
                meter.dmabufs += 1;
            }
        }
        Some(meter)
    }

    /// One process plus another, for the whole tree.
    fn add(self, other: Self) -> Self {
        Meter {
            rss_kib: self.rss_kib + other.rss_kib,
            fds: self.fds + other.fds,
            dmabufs: self.dmabufs + other.dmabufs,
        }
    }

    /// The larger of two readings, field by field.
    fn peak(self, other: Self) -> Self {
        Meter {
            rss_kib: self.rss_kib.max(other.rss_kib),
            fds: self.fds.max(other.fds),
            dmabufs: self.dmabufs.max(other.dmabufs),
        }
    }
}

/// One reading of the session, in KiB.
#[derive(Clone, Copy)]
struct Sample {
    /// The server: decodes frames, owns the pictures and their placements.
    tui: Meter,
    /// The client: the compositor that captures the window and encodes it.
    gui: Meter,
    /// Everything the server spawned, `tui` included: the client, `weston-flower`.
    tree: Meter,
}

/// The process's resident set, in KiB, or `None` when it is gone.
fn rss_kib(pid: u32) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kib| kib.parse().ok())
}

/// Every descendant of `pid`, children before parents, so that killing in order works.
fn descendants(pid: u32, out: &mut Vec<u32>) {
    if let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) {
        for task in tasks.flatten() {
            if let Ok(children) = fs::read_to_string(task.path().join("children")) {
                for child in children.split_whitespace().filter_map(|c| c.parse::<u32>().ok()) {
                    out.push(child);
                    descendants(child, out);
                }
            }
        }
    }
}

/// The whole tree, dead. Dropping the `Terminal` only reaps the direct child, and a session
/// whose server is killed that way leaves the client and `weston-flower` behind: this
/// test's whole job is to leave nothing running, whatever the assertion says.
fn kill_tree(pid: u32) {
    let mut pids = Vec::new();
    descendants(pid, &mut pids);
    pids.reverse();
    pids.push(pid);
    // Best effort, one call: a process that already exited turns its argument into a
    // harmless error, and there is no dependency here for a library `kill(2)`.
    let mut kill = std::process::Command::new("kill");
    kill.arg("-9");
    for pid in &pids {
        kill.arg(pid.to_string());
    }
    let _ = kill.status();
}

/// The first descendant of `pid` whose argv0 ends in `name`.
fn descendant_named(pid: u32, name: &str) -> Option<u32> {
    let mut pids = Vec::new();
    descendants(pid, &mut pids);
    pids.into_iter().find(|candidate| {
        fs::read(format!("/proc/{candidate}/cmdline"))
            .ok()
            .and_then(|cmdline| {
                cmdline
                    .split(|b| *b == 0)
                    .next()
                    .map(<[u8]>::to_vec)
            })
            .is_some_and(|argv0| argv0.ends_with(name.as_bytes()))
    })
}

/// A binary of this workspace, beside the `tuigui` this test was built with.
///
/// `CARGO_BIN_EXE_*` is only defined for the package under test, and these two belong to
/// other packages, so the path is derived rather than handed over. A missing one is a build
/// that has not produced it, which is said here instead of as a session that cannot start.
fn half(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_BIN_EXE_tuigui")).with_file_name(name);
    assert!(
        path.exists(),
        "{} is not beside tuigui; build the binaries first",
        path.display()
    );
    path
}

/// `weston-flower` from the dev shell, looked up on `PATH` rather than run: with no
/// compositor of its own it connects to whatever `WAYLAND_DISPLAY` names, so a test that ran
/// it here would put a window on the user's desktop instead of on the pane.
fn require_weston_flower() {
    let found = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .any(|dir| dir.join("weston-flower").is_file());
    assert!(
        found,
        "weston-flower is not on PATH; run these tests inside `nix develop`"
    );
}

/// One reading of both halves and everything under them.
fn sample(server: u32, client: u32) -> Sample {
    let mut tree = Vec::new();
    descendants(server, &mut tree);
    tree.push(server);
    Sample {
        tui: Meter::of(server).expect("the server's footprint is readable"),
        gui: Meter::of(client).expect("the client's footprint is readable"),
        tree: tree
            .iter()
            .filter_map(|pid| Meter::of(*pid))
            .fold(Meter::default(), Meter::add),
    }
}

#[test]
fn neither_half_grows_while_streaming() -> termlens::Result<()> {
    require_weston_flower();
    let runtime = common::runtime_dir("memory-leak");
    // The flower never stops drawing, so every turn of the session is a frame: an idle
    // stream would leave the memory flat for reasons that are not the code's.
    let runnable = common::script("memory-leak", "exec weston-flower");

    // The two halves started as the tests that need both start them: `tui` runs its command
    // in a pty and keeps serving, and the command is `gui`, the client that draws into the
    // pane. Measuring them apart is the point — they own different halves of a frame.
    let mut session = Terminal::builder()
        .size(SIZE.0, SIZE.1)
        // What `tui` is: a terminal that speaks the graphics protocol. Without this the
        // capability probe goes unanswered, and the client's first transmit waits for a
        // reply that never comes.
        .graphics(Graphics::Kitty)
        .cell_size(8, 16)
        .env("XDG_RUNTIME_DIR", &runtime)
        .timeout(Duration::from_secs(180))
        .arg(half("gui"))
        .arg("--channel")
        .arg("unix")
        // The default codec, AV1: dmabuf capture and the GPU encoder are that path, and a
        // leak in the capture or encode side is invisible under JPEG, which has neither.
        .arg(&runnable)
        .spawn(half("tui"))?;

    // The first picture is what makes the session a stream rather than a startup: before it
    // the server has drawn nothing, and nothing that holds a frame exists.
    session.wait_until(|screen| screen.graphics().total() > 0)?;
    let server = session.pid().expect("the server is running");
    let client = descendant_named(server, "gui").expect("the client is running under the server");

    // Warm-up. The last sample is the baseline a leak is measured against.
    let warmup_end = Instant::now() + WARMUP;
    let mut baseline = sample(server, client);
    while Instant::now() < warmup_end {
        thread::sleep(EVERY);
        baseline = sample(server, client);
    }
    let before = session.screen().graphics().total();
    eprintln!(
        "[memory-leak] baseline: tui {} MiB/{} fd/{} dmabuf, gui {} MiB/{} fd/{} dmabuf, \
         tree {} MiB/{} fd/{} dmabuf, {before} pictures",
        baseline.tui.rss_kib / 1024,
        baseline.tui.fds,
        baseline.tui.dmabufs,
        baseline.gui.rss_kib / 1024,
        baseline.gui.fds,
        baseline.gui.dmabufs,
        baseline.tree.rss_kib / 1024,
        baseline.tree.fds,
        baseline.tree.dmabufs,
    );

    // The measurement: the stream keeps drawing, both halves keep working, and what they
    // hold is sampled as it goes. The pictures that arrive across the window are the other
    // half of the verdict — growth while nothing is drawn proves nothing.
    let measure_end = Instant::now() + MEASURE;
    let mut last = baseline;
    let mut worst = baseline;
    while Instant::now() < measure_end {
        thread::sleep(EVERY);
        last = sample(server, client);
        worst = Sample {
            tui: worst.tui.peak(last.tui),
            gui: worst.gui.peak(last.gui),
            tree: worst.tree.peak(last.tree),
        };
        eprintln!(
            "[memory-leak] tui {} MiB/{} fd/{} dmabuf, gui {} MiB/{} fd/{} dmabuf, \
             tree {} MiB/{} fd/{} dmabuf",
            last.tui.rss_kib / 1024,
            last.tui.fds,
            last.tui.dmabufs,
            last.gui.rss_kib / 1024,
            last.gui.fds,
            last.gui.dmabufs,
            last.tree.rss_kib / 1024,
            last.tree.fds,
            last.tree.dmabufs,
        );
    }
    let after = session.screen().graphics().total();

    // Tear the tree down before judging: a failing assertion must not leave a repainting
    // client and `weston-flower` behind.
    kill_tree(server);
    drop(session);

    assert!(
        after > before,
        "the stream kept drawing through the window: {before} pictures before it, {after} after"
    );
    let report = || {
        let one = |name: &str, base: Meter, last: Meter, peak: Meter| {
            format!(
                "{name} {} MiB/{} fd/{} dmabuf -> {} MiB/{} fd/{} dmabuf \
                 (peak {} MiB/{} fd/{} dmabuf)",
                base.rss_kib / 1024,
                base.fds,
                base.dmabufs,
                last.rss_kib / 1024,
                last.fds,
                last.dmabufs,
                peak.rss_kib / 1024,
                peak.fds,
                peak.dmabufs,
            )
        };
        format!(
            "{}, {}, {}, {} pictures drawn",
            one("tui", baseline.tui, last.tui, worst.tui),
            one("gui", baseline.gui, last.gui, worst.gui),
            one("tree", baseline.tree, last.tree, worst.tree),
            after - before,
        )
    };
    for (what, base, last) in [
        ("tui", baseline.tui, last.tui),
        ("gui", baseline.gui, last.gui),
        ("the session tree", baseline.tree, last.tree),
    ] {
        let mib = |from: u64, to: u64| to.saturating_sub(from) / 1024;
        let count = |from: usize, to: usize| to.saturating_sub(from);
        assert!(
            mib(base.rss_kib, last.rss_kib) <= MAX_GROWTH_MIB,
            "{what} grew {} MiB over {MEASURE:?} of streaming: {}",
            mib(base.rss_kib, last.rss_kib),
            report(),
        );
        assert!(
            count(base.fds, last.fds) <= MAX_FD_GROWTH,
            "{what} opened {} more descriptors over {MEASURE:?} of streaming: {}",
            count(base.fds, last.fds),
            report(),
        );
        assert!(
            count(base.dmabufs, last.dmabufs) <= MAX_FD_GROWTH,
            "{what} held {} more dmabufs after {MEASURE:?} of streaming: {}",
            count(base.dmabufs, last.dmabufs),
            report(),
        );
    }
    Ok(())
}

/// `cmatrix` from the dev shell, checked rather than assumed: a missing one fails here, naming
/// what is missing, instead of as a session that draws nothing.
fn require_cmatrix() {
    let found = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .any(|dir| dir.join("cmatrix").is_file());
    assert!(
        found,
        "cmatrix is not on PATH; run these tests inside `nix develop`"
    );
}

/// A command that keeps drawing, with no client at all, does not grow the server.
///
/// Nothing is captured and nothing is placed: the whole of the path is the pty's bytes through
/// the rewrite and the scan, which is what `tui` is when it is run on its own. `cmatrix` draws
/// forever, so every second of it is a second of that path.
#[test]
fn a_command_that_keeps_drawing_does_not_grow_the_server() -> termlens::Result<()> {
    leak_check(&half("tui"))
}

/// The same, on the build that carries the profiler's tracing.
///
/// The spans are the difference: every chunk enters and leaves several, and a subscriber that
/// keeps something per event turns a stream of chunks into a stream of memory. The binary is
/// built by hand — a feature cannot be turned on for another package's binary from here:
///
/// ```text
/// cargo build -p tui --features tracy --bins
/// cp target/debug/tui target/debug/tui-tracy
/// ```
#[test]
fn a_traced_command_that_keeps_drawing_does_not_grow_the_server() -> termlens::Result<()> {
    let traced = half("tui").with_file_name("tui-tracy");
    if !traced.exists() {
        eprintln!(
            "skipping: {} is not built; build `tui` with `--features tracy` and copy it there",
            traced.display()
        );
        return Ok(());
    }
    leak_check(&traced)
}

/// Run `server` on `cmatrix` and assert its resident set does not climb while it draws.
fn leak_check(server: &Path) -> termlens::Result<()> {
    require_cmatrix();
    let runtime = common::runtime_dir("memory-leak-cmatrix");
    let mut session = Terminal::builder()
        .size(SIZE.0, SIZE.1)
        .graphics(Graphics::Kitty)
        .cell_size(8, 16)
        .env("XDG_RUNTIME_DIR", &runtime)
        // Longer than the warm-up and the measurement together: the session is meant to still be
        // drawing at the last sample, not to have ended under it.
        .timeout(Duration::from_secs(300))
        .arg("cmatrix")
        .spawn(server)?;

    // The first characters are what say it is drawing rather than starting.
    session.wait_until(|screen| !screen.full_text().trim().is_empty())?;
    let pid = session.pid().expect("the server is running");

    // Slept between probes, never to decide anything: the readings are the verdict.
    let mut baseline = Meter::of(pid).expect("the server's footprint is readable");
    let warmup_end = Instant::now() + WARMUP;
    while Instant::now() < warmup_end {
        thread::sleep(EVERY);
        baseline = Meter::of(pid).expect("the server's footprint is readable");
    }

    let before = baseline.rss_kib;
    let mut peak = baseline;
    let measure_end = Instant::now() + MEASURE;
    while Instant::now() < measure_end {
        thread::sleep(EVERY);
        peak = peak.peak(Meter::of(pid).expect("the server's footprint is readable"));
    }

    assert!(
        peak.rss_kib < before + MAX_GROWTH_MIB * 1024,
        "{} grew from {} MiB to {} MiB over {MEASURE:?} of a command that keeps drawing",
        server.display(),
        before / 1024,
        peak.rss_kib / 1024
    );
    Ok(())
}
