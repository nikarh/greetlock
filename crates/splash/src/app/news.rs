//! What the boot is doing, how long it still takes, and the way to the login screen.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{App, Phase};
use crate::systemd::{Happened, now};
use crate::times;

/// So that nothing flashes by.
const SHOWN_AT_LEAST: Duration = Duration::from_millis(700);
/// How often the bar moves.
const BAR: Duration = Duration::from_millis(50);
/// The login screen should be there by then, or else the console is more use than an old picture.
const LOGIN_TAKES: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct News {
    /// Since when the step on the screen is there
    step_since: Option<Instant>,
    next: Option<Instant>,
    /// When it is over even if no login screen says that it is there
    pub over: Option<Instant>,
}

impl App {
    pub(super) fn read_systemd(&mut self) {
        for happened in self.systemd.read() {
            match happened {
                Happened::Ended { unit, needed } => {
                    if needed {
                        self.times.done(&unit, now());
                    }
                }
                Happened::StartedOver => self.real_system = true,
                Happened::Listed if std::mem::take(&mut self.real_system) => {
                    let jobs: HashSet<&str> = self.systemd.boot.units_with_jobs().collect();
                    self.times.real_system(&jobs);
                }
                Happened::Listed => {}
            }
        }
        let failed = self.systemd.boot.failures().len();
        let failures = match failed {
            0 => String::new(),
            1 => "1 service failed".into(),
            _ => format!("{failed} services failed"),
        };
        if self.state.variables.failures != failures {
            self.state.variables.failures = failures;
            self.redraw();
        }
        self.news.next = Some(Instant::now());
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

        let step = if self.asks() {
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
                Some(left) if !self.asks() && !left.is_zero() => wake(left),
                _ => {
                    self.news.step_since = (!step.is_empty()).then_some(at);
                    self.state.variables.step = step;
                    self.redraw();
                }
            }
        }

        // The bar and the field have the same place
        let progress = self
            .times
            .progress(clock)
            .filter(|_| self.state.field.hidden);
        let (part, left) = match progress {
            Some((part, left)) => {
                wake(BAR);
                (Some(part), format!("{} s", left.as_millis().div_ceil(1000)))
            }
            None => (None, String::new()),
        };
        let part = part.map(|part| f32::from(part) / 1000.0);
        if part != self.state.progress || left != self.state.variables.left {
            self.state.progress = part;
            self.state.variables.left = left;
            self.redraw();
        }
        self.news.next = next.map(|after| at + after);
    }

    /// The boot is done. If a login screen comes, the picture stays until it says that it is there.
    pub(super) fn boot_done(&mut self) {
        if self.config.splash.handover && self.systemd.login_comes() {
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
        if self.in_real_system
            && let Err(error) = self.times.save(Path::new(times::FILE), now())
        {
            tracing::warn!("this boot can't be remembered: {error}");
        }
    }
}
