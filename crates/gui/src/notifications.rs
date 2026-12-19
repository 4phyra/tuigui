//! Log records as ratatui notifications.
//!
//! The [`Subscriber`] is the `log::Log` this crate installs: every record still goes to the log
//! file, and `warn`/`error` records are sent over a channel for the pane's
//! [`Notifications`] component to show as toasts.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use flume::{Receiver, Sender};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::Frame;
use ratatui_notifications::{
    Anchor, Animation, AutoDismiss, Level, Notification, Overflow, SizeConstraint, SlideDirection,
};

use std::io::Write as _;

/// How long a toast stays up before dismissing itself.
const DWELL: Duration = Duration::from_secs(4);

fn channel() -> &'static (Sender<Notification>, Receiver<Notification>) {
    static CHANNEL: OnceLock<(Sender<Notification>, Receiver<Notification>)> = OnceLock::new();
    CHANNEL.get_or_init(flume::unbounded)
}

/// The process's log subscriber: writes the log file and sends toast-worthy records.
pub struct Subscriber {
    file: Mutex<std::fs::File>,
    queue: Sender<Notification>,
}

impl Subscriber {
    /// Open `path` for appending logs.
    pub fn new(path: &std::path::Path) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            file: Mutex::new(file),
            queue: channel().0.clone(),
        })
    }
}

impl log::Log for Subscriber {
    // Nothing here is instrumented: `tracing` forwards to `log` (the workspace enables its
    // `log` feature), so a span created inside the logger is logged by the logger —
    // unbounded recursion that overflows the stack at startup.
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if let Ok(mut file) = self.file.lock() {
            // A failure to write is dropped: a diagnostic must not be able to stop what it
            // is describing, and the only place to report it is this file.
            let _ = writeln!(
                file,
                "{}: {}",
                record.level().as_str().to_lowercase(),
                record.args()
            );
        }
        if !matches!(record.level(), log::Level::Warn | log::Level::Error) {
            return;
        }
        let toast_level = level(record.level());
        let message = record.args().to_string();
        // The crate draws the block to the full max height it is given, so the height has to be
        // the text's own: borders plus its lines.
        let lines = message.lines().count().max(1) as u16;
        let Ok(notification) = Notification::new(message)
            .title(format!("{toast_level:?}").to_lowercase())
            .level(toast_level)
            .anchor(Anchor::TopRight)
            .animation(Animation::Slide)
            .slide_direction(SlideDirection::FromTop)
            .fade(true)
            .style(Style::new().bg(Color::Rgb(40, 40, 44)))
            .max_size(
                SizeConstraint::Percentage(0.4),
                SizeConstraint::Absolute(lines + 2),
            )
            .auto_dismiss(AutoDismiss::After(DWELL))
            .build()
        else {
            return;
        };
        let _ = self.queue.send(notification);
    }

    fn flush(&self) {}
}

/// The pane's notifications: drains the queued toasts and draws them.
pub struct Notifications {
    inner: ratatui_notifications::Notifications,
    queue: Receiver<Notification>,
}

impl Notifications {
    pub fn new() -> Self {
        Self {
            inner: ratatui_notifications::Notifications::new()
                .max_concurrent(Some(5))
                .overflow(Overflow::DiscardOldest),
            queue: channel().1.clone(),
        }
    }

    /// Take every queued notification and add it to the manager.
    fn drain(&mut self) {
        for notification in self.queue.try_iter() {
            let _ = self.inner.add(notification);
        }
    }

    /// Advance animations and auto-dismissal by one frame's length.
    pub fn tick(&mut self, delta: Duration) {
        self.inner.tick(delta);
    }

    /// Draw the toasts over `area`.
    pub fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.drain();
        self.inner.render(frame, area);
    }

    /// Whether a toast is still animating or waiting to dismiss itself.
    pub fn is_animating(&self) -> bool {
        self.inner.has_notification()
    }
}

fn level(level: log::Level) -> Level {
    match level {
        log::Level::Error => Level::Error,
        log::Level::Warn => Level::Warn,
        log::Level::Info | log::Level::Debug | log::Level::Trace => {
            unreachable!("the subscriber filters records above warn out")
        }
    }
}
