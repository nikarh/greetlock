//! What is known about the boot: the jobs that systemd has to do, what the login screen waits for, and what failed.
//! Times are on the monotonic clock.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::time::Duration;

/// A step that is over this quickly isn't worth a word.
const WORTH_IT: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Start,
    Stop,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub unit: String,
    pub kind: Kind,
    /// Since when it isn't waiting for others any more
    pub running: Option<Duration>,
}

#[derive(Debug, Default)]
struct Unit {
    description: String,
    after: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub unit: String,
    pub description: String,
    /// It took too long
    pub late: bool,
    /// The login screen was waiting for it
    pub needed: bool,
}

#[derive(Debug, Default)]
pub struct Boot {
    jobs: BTreeMap<u32, Job>,
    units: HashMap<String, Unit>,
    /// What the login screen is, or what has to be there before it. The first that has a job counts
    goals: Vec<String>,
    /// The latest is the last
    failures: Vec<Failure>,
}

impl Boot {
    /// The jobs of another systemd. What failed before still did.
    pub fn starts_over(&mut self) {
        self.jobs.clear();
        self.units.clear();
        self.goals.clear();
    }

    pub fn set_goals(&mut self, goals: Vec<String>) {
        self.goals = goals;
    }

    /// All there are. Returns the units that nothing is known about.
    pub fn list_jobs(
        &mut self,
        jobs: impl Iterator<Item = (u32, Job)>,
        now: Duration,
    ) -> Vec<String> {
        let mut before = std::mem::take(&mut self.jobs);
        let mut new = Vec::new();
        for (id, mut job) in jobs {
            // Since when is only known here
            let since = before.remove(&id).and_then(|job| job.running);
            job.running = job.running.map(|_| since.unwrap_or(now));
            if !self.units.contains_key(&job.unit) {
                self.units.insert(job.unit.clone(), Unit::default());
                new.push(job.unit.clone());
            }
            self.jobs.insert(id, job);
        }
        new
    }

    pub fn describe(&mut self, unit: &str, description: String) {
        self.units.entry(unit.into()).or_default().description = description;
    }

    pub fn comes_after(&mut self, unit: &str, after: Vec<String>) {
        self.units.entry(unit.into()).or_default().after = after;
    }

    pub fn job_runs(&mut self, id: u32, now: Duration) {
        if let Some(job) = self.jobs.get_mut(&id) {
            job.running.get_or_insert(now);
        }
    }

    /// Returns whether the login screen had to wait for it.
    pub fn job_ended(&mut self, id: u32, unit: &str, result: &str) -> bool {
        let needed = self.needed().is_some_and(|needed| needed.contains(unit));
        let job = self.jobs.remove(&id);
        let started = job.is_none_or(|job| job.kind == Kind::Start);
        // "dependency" says that something else has failed, which is there as well
        if started && ["failed", "timeout"].contains(&result) {
            self.failures.retain(|failure| failure.unit != unit);
            self.failures.push(Failure {
                unit: unit.into(),
                description: self.description(unit).into(),
                late: result == "timeout",
                needed,
            });
        }
        needed
    }

    pub fn failures(&self) -> &[Failure] {
        &self.failures
    }

    pub fn has_job(&self, unit: &str) -> bool {
        self.jobs.values().any(|job| job.unit == unit)
    }

    pub fn units_with_jobs(&self) -> impl Iterator<Item = &str> {
        self.jobs.values().map(|job| job.unit.as_str())
    }

    /// What the machine is doing if it isn't starting.
    pub fn ending(&self) -> Option<&'static str> {
        let starting = |unit: &str| {
            let mut jobs = self.jobs.values();
            jobs.any(|job| job.kind == Kind::Start && job.unit == unit)
        };
        let restarts = ["reboot.target", "kexec.target", "soft-reboot.target"];
        if restarts.into_iter().any(starting) {
            Some("Restarting")
        } else if ["poweroff.target", "halt.target"].into_iter().any(starting) {
            Some("Shutting down")
        } else {
            None
        }
    }

    fn description<'a>(&'a self, unit: &'a str) -> &'a str {
        let known = self.units.get(unit).map(|u| u.description.as_str());
        known.filter(|d| !d.is_empty()).unwrap_or(unit)
    }

    /// The units that the login screen still waits for, and itself: those that come before it and have a job as well.
    /// `None` if nothing leads there.
    pub fn needed(&self) -> Option<HashSet<&str>> {
        let waiting: HashSet<&str> = self
            .jobs
            .values()
            .filter(|job| job.kind == Kind::Start)
            .map(|job| job.unit.as_str())
            .collect();
        let goal = self.goals.iter().find(|g| waiting.contains(g.as_str()))?;
        let mut needed = HashSet::from([goal.as_str()]);
        let mut next = VecDeque::from([goal.as_str()]);
        while let Some(unit) = next.pop_front() {
            for before in self.units.get(unit).iter().flat_map(|unit| &unit.after) {
                if waiting.contains(before.as_str()) && needed.insert(before) {
                    next.push_back(before);
                }
            }
        }
        Some(needed)
    }

    /// What takes the time now: the unit, and since when. Of several the one that has been at it for the longest.
    pub fn step(&self) -> Option<(&str, Duration)> {
        let needed = self.needed();
        // Nobody waits for a login screen when the machine shuts down
        let wanted = |job: &&Job| match &needed {
            Some(needed) => job.kind == Kind::Start && needed.contains(job.unit.as_str()),
            None => job.kind == Kind::Stop,
        };
        let running = self.jobs.values().filter(wanted);
        running
            .filter_map(|job| Some((job.unit.as_str(), job.running?)))
            .min_by_key(|(_, since)| *since)
    }

    /// The step in words, or how long until there is one.
    pub fn words(
        &self,
        limit: Option<Duration>,
        now: Duration,
    ) -> Result<String, Option<Duration>> {
        let Some((unit, since)) = self.step() else {
            return Err(None);
        };
        let takes = now.saturating_sub(since);
        if takes < WORTH_IT {
            return Err(Some(WORTH_IT.saturating_sub(takes)));
        }
        let description = self.description(unit);
        // Services describe what they do, the others what they are
        let verb = match (self.needed().is_some(), unit.rsplit('.').next()) {
            (false, _) => "Stopping ",
            (true, Some("device")) => "Waiting for ",
            (true, Some("mount" | "automount" | "swap")) => "Mounting ",
            (true, _) => "",
        };
        let mut words = format!("{verb}{description}");
        if takes >= Duration::from_secs(5) {
            let _ = write!(words, ", {} s", takes.as_secs());
            if let Some(limit) = limit {
                let _ = write!(words, " of {} s", limit.as_secs());
            }
        }
        Ok(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// home.mount waits for the device, and the login screen for home.mount. Nobody waits for the clock.
    fn boot() -> Boot {
        let mut boot = Boot::default();
        let job = |unit: &str, runs: bool| Job {
            unit: unit.into(),
            kind: Kind::Start,
            running: runs.then_some(Duration::ZERO),
        };
        let jobs = [
            (1, job("greetd.service", false)),
            (2, job("home.mount", false)),
            (3, job("dev-sdb.device", true)),
            (4, job("clock.service", true)),
        ];
        assert_eq!(boot.list_jobs(jobs.into_iter(), at(100)).len(), 4);
        boot.set_goals(vec!["greetd.service".into(), "default.target".into()]);
        for (unit, description, after) in [
            (
                "greetd.service",
                "Login",
                &["home.mount", "gone.service"][..],
            ),
            ("home.mount", "/home", &["dev-sdb.device"]),
            ("dev-sdb.device", "WDC 1234", &[]),
            ("clock.service", "Set the clock", &[]),
        ] {
            boot.describe(unit, description.into());
            boot.comes_after(unit, after.iter().map(|&a| a.to_owned()).collect());
        }
        boot
    }

    #[test]
    fn the_step_is_what_the_login_screen_waits_for() {
        let mut boot = boot();
        assert_eq!(boot.step(), Some(("dev-sdb.device", at(100))));
        assert_eq!(boot.words(None, at(200)), Err(Some(at(300))));
        let words = boot.words(None, at(1000)).unwrap();
        assert_eq!(words, "Waiting for WDC 1234");
        let words = boot.words(Some(at(90_000)), at(12_200)).unwrap();
        assert_eq!(words, "Waiting for WDC 1234, 12 s of 90 s");

        assert!(boot.job_ended(3, "dev-sdb.device", "done"));
        assert_eq!(boot.step(), None);
        boot.job_runs(2, at(12_300));
        let words = boot.words(None, at(13_000)).unwrap();
        assert_eq!(words, "Mounting /home");
        assert_eq!(boot.failures(), []);
    }

    #[test]
    fn failures() {
        let mut boot = boot();
        assert!(!boot.job_ended(4, "clock.service", "failed"));
        assert!(boot.job_ended(3, "dev-sdb.device", "timeout"));
        assert!(boot.job_ended(2, "home.mount", "dependency"));
        let found: Vec<_> = boot
            .failures()
            .iter()
            .map(|f| (f.description.as_str(), f.late, f.needed))
            .collect();
        assert_eq!(
            found,
            [("Set the clock", false, false), ("WDC 1234", true, true)]
        );
    }

    #[test]
    fn a_new_list_keeps_since_when() {
        let mut boot = boot();
        let job = |running| Job {
            unit: "dev-sdb.device".into(),
            kind: Kind::Start,
            running,
        };
        let listed = [(3, job(Some(at(0)))), (9, job(None))];
        assert_eq!(boot.list_jobs(listed.into_iter(), at(900)), [""; 0]);
        assert_eq!(boot.jobs[&3].running, Some(at(100)));
        assert_eq!(boot.jobs[&9].running, None);
        assert!(!boot.has_job("greetd.service"));
        // Without a way to the login screen only what stops counts
        assert_eq!(boot.step(), None);
    }

    #[test]
    fn loops_end() {
        let mut boot = boot();
        boot.comes_after("dev-sdb.device", vec!["greetd.service".into()]);
        assert_eq!(boot.needed().unwrap().len(), 3);
    }
}
