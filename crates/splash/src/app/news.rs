//! What the boot is doing, how long it still takes, and the way to the login screen.

use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use greetlock_scene::scene::Status;

use super::{App, Phase};
use crate::journal::Journal;
use crate::systemd::{Happened, now};
use crate::times;

/// So that nothing flashes by.
const SHOWN_AT_LEAST: Duration = Duration::from_millis(700);
/// The others are in the log.
const MOST_FAILURES: usize = 3;
/// How often the bar moves.
const BAR: Duration = Duration::from_millis(50);
/// The login screen should be there by then, or else the console is more use than an old picture.
const LOGIN_TAKES: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct News {
    /// Since when the step on the screen is there
    step_since: Option<Instant>,
    next: Option<Instant>,
    /// The boot is, and only greetd may still come
    done: bool,
    /// The machine shuts down or updates instead of starting: in words, for as long as there is no message
    doing: &'static str,
    /// What somebody wants to have on the screen
    message: String,
    /// How far the updates are, in percent
    percent: Option<u8>,
    /// No login screen will come
    pub hopeless: bool,
    /// The last words of what failed, by the name of the unit
    words: Vec<(String, Journal)>,
    /// When it is over even if no login screen says that it is there
    pub over: Option<Instant>,
}

impl App {
    pub(super) fn read_systemd(&mut self) {
        for happened in self.systemd.read() {
            match happened {
                Happened::Ended { unit, needed } => {
                    self.times.done(&unit, needed, now());
                }
                Happened::StartedOver => self.real_system = true,
                Happened::Listed if std::mem::take(&mut self.real_system) => {
                    let jobs: HashSet<&str> = self.systemd.boot.units_with_jobs().collect();
                    self.times.real_system(&jobs);
                }
                Happened::Listed => {
                    if let Some(ending) = self.systemd.boot.ending() {
                        self.news.percent = None;
                        self.doing(ending);
                    }
                }
                Happened::Hopeless => self.news.hopeless = true,
            }
        }
        if self.news.hopeless && self.news.words.is_empty() {
            let failures = self
                .systemd
                .boot
                .failures()
                .iter()
                .rev()
                .take(MOST_FAILURES);
            let words = failures.filter_map(|f| Some((f.unit.clone(), Journal::of_unit(&f.unit)?)));
            self.news.words = words.collect();
        }
        self.show_failures();
        // Somebody took it away again
        let waits = self.news.done && self.phase == Phase::Shown && !self.news.hopeless;
        if waits && !self.systemd.greetd_comes() {
            self.over();
        }
        self.news.next = Some(Instant::now());
    }

    /// So that `show_news` looks before the next picture.
    pub(super) fn news_changed(&mut self) {
        self.news.next = Some(Instant::now());
    }

    fn doing(&mut self, what: &'static str) {
        self.news.doing = what;
        self.show_message();
    }

    pub(super) fn message(&mut self, text: &str) {
        text.clone_into(&mut self.news.message);
        self.show_message();
    }

    pub(super) fn hide_message(&mut self, text: &str) {
        if self.news.message == text {
            self.message("");
        }
    }

    pub(super) fn show_message(&mut self) {
        let checking = self.state.field.status == Status::Checking;
        let text = match self.news.message.as_str() {
            "" if checking => "Checking…",
            "" => self.news.doing,
            message => message,
        };
        if self.state.variables.info != text {
            text.clone_into(&mut self.state.variables.info);
            self.redraw();
        }
    }

    /// By Plymouth's names.
    pub(super) fn mode(&mut self, mode: &str) {
        self.news.percent = None;
        self.doing(match mode {
            "shutdown" => "Shutting down",
            "reboot" => "Restarting",
            "updates" => "Installing updates, keep the computer on",
            "system-upgrade" => "Upgrading the system, keep the computer on",
            "firmware-upgrade" => "Updating the firmware, keep the computer on",
            "system-reset" => "Resetting the system, keep the computer on",
            _ => "",
        });
    }

    pub(super) fn percent(&mut self, percent: u8) {
        self.news.percent = Some(percent);
        self.news_changed();
    }

    pub(super) fn journals(&self) -> impl Iterator<Item = &Journal> {
        let words = self.news.words.iter().map(|(_, journal)| journal);
        words.chain(&self.log)
    }

    pub(super) fn read_journals(&mut self) {
        for (_, journal) in &mut self.news.words {
            journal.read();
        }
        if self.log.as_mut().is_some_and(Journal::read) {
            self.redraw();
        }
        self.show_failures();
    }

    /// How many there are, or all about them if that is why nothing else happens.
    fn show_failures(&mut self) {
        let failed = self.systemd.boot.failures().len();
        let failures = match failed {
            _ if self.news.hopeless => self.about_failures(),
            0 => String::new(),
            1 => "1 service failed".into(),
            _ => format!("{failed} services failed"),
        };
        if self.state.variables.failures != failures {
            self.state.variables.failures = failures;
            self.redraw();
        }
    }

    fn about_failures(&self) -> String {
        let mut text = "The login screen can't start\n".to_owned();
        for failure in self
            .systemd
            .boot
            .failures()
            .iter()
            .rev()
            .take(MOST_FAILURES)
        {
            let what = if failure.late {
                "took too long"
            } else {
                "failed"
            };
            let _ = write!(text, "\n{}: {what}\n", failure.description);
            let words = self
                .news
                .words
                .iter()
                .find(|(unit, _)| *unit == failure.unit);
            for line in words.iter().flat_map(|(_, journal)| journal.last(3)) {
                text.extend(line.chars().take(110));
                text.push('\n');
            }
        }
        text + "\nEscape: the log. Enter: the console"
    }

    pub(super) fn next_news(&self) -> Option<Instant> {
        let retry = self.systemd.next_wake();
        [self.news.next, self.news.over, retry]
            .into_iter()
            .flatten()
            .min()
    }

    /// Whether the field waits for somebody.
    fn asks(&self) -> bool {
        self.prompt.is_some()
    }

    pub(super) fn show_news(&mut self, at: Instant) {
        if self.phase != Phase::Shown {
            if self.news.over.is_some_and(|over| over <= at) {
                tracing::warn!("no login screen said that it is there");
                self.phase = Phase::Over;
            }
            return;
        }
        let clock = now();
        self.times.wait(self.asks(), clock);
        if self.news.next.is_none_or(|next| next > at) {
            return;
        }
        let mut next: Option<Duration> = None;
        let mut wake = |after: Duration| next = Some(next.map_or(after, |n| n.min(after)));

        // The step and the field have the same place, which the field keeps while its answer is checked
        let step = if !self.state.field.hidden || self.news.hopeless {
            String::new()
        } else {
            match self.systemd.step() {
                Ok(step) => {
                    // For the seconds in it
                    wake(Duration::from_millis(500));
                    step
                }
                Err(until) => {
                    if let Some(until) = until {
                        wake(until);
                    }
                    String::new()
                }
            }
        };
        if step != self.state.variables.step {
            let shown = self.news.step_since.map(|since| at.duration_since(since));
            match shown.and_then(|shown| SHOWN_AT_LEAST.checked_sub(shown)) {
                Some(left) if self.state.field.hidden && !left.is_zero() => wake(left),
                _ => {
                    self.news.step_since = (!step.is_empty()).then_some(at);
                    self.state.variables.step = step;
                    self.redraw();
                }
            }
        }

        // The bar and the field have the same place
        let free = self.state.field.hidden && !self.news.hopeless;
        let starting = self.news.doing.is_empty();
        let progress = self.times.progress(clock).filter(|_| starting);
        let (part, left) = match (self.news.percent, progress) {
            (Some(percent), _) if free => (Some(u16::from(percent) * 10), format!("{percent} %")),
            (None, Some((part, left))) if free => {
                wake(BAR);
                (Some(part), format!("{} s", left.as_millis().div_ceil(1000)))
            }
            _ => (None, String::new()),
        };
        let part = part.map(|part| f32::from(part) / 1000.0);
        if part != self.state.progress || left != self.state.variables.left {
            self.state.progress = part;
            self.state.variables.left = left;
            self.redraw();
        }
        self.news.next = next.map(|after| at + after);
    }

    /// Somebody says that the splash isn't needed any more.
    pub(super) fn quit(&mut self) {
        // It can still wait for something, and the splash says for what
        self.news.done = true;
        let stays = self.systemd.greetd_comes() || self.news.hopeless;
        if !stays || self.systemd.shell_comes() {
            self.over();
        }
    }

    /// Lets a login screen draw. The picture stays until it says that it is there.
    pub(super) fn hand_over(&mut self) {
        if self.config.splash.handover {
            tracing::info!("the login screen can come");
            self.deactivate();
            self.control.for_all = true;
            self.news.over = Some(Instant::now() + LOGIN_TAKES);
        } else {
            self.over();
        }
    }

    /// Somebody else is on the screen now, or the console can be.
    pub(super) fn over(&mut self) {
        self.phase = Phase::Over;
        let started = self.in_real_system && self.news.doing.is_empty();
        let finished = started && !self.news.hopeless && !self.systemd.shell_comes();
        if finished && let Err(error) = self.times.save(Path::new(times::FILE), now()) {
            tracing::warn!("this boot can't be remembered: {error}");
        }
    }
}
