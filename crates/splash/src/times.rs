//! How long the last boots took, and from that how far this one is. Times in milliseconds since the kernel started, without
//! those in which a question waited for somebody.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::Path;
use std::time::Duration;

use greetlock_os::files;
use serde::{Deserialize, Serialize};

pub use greetlock_scene::manifest::BOOTS as FILE;

const KEPT: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    boot: Vec<Past>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Past {
    /// Until the login screen was there
    whole: u64,
    /// When what it waited for was done. Those in the initramfs have an "initrd/" in front
    done: BTreeMap<String, u64>,
}

#[derive(Debug, Default)]
pub struct Times {
    /// What the boots before this one say, in the order of time
    expected: Vec<(String, u64)>,
    whole: u64,
    /// What the login screen waited for
    done: BTreeMap<String, u64>,
    /// That, and all the rest
    ended: HashSet<String>,
    in_real_system: bool,
    waited: Duration,
    waits_since: Option<Duration>,
    position: u64,
    moved: u64,
}

fn middle(mut times: Vec<u64>) -> Option<u64> {
    times.sort_unstable();
    times.get(times.len() / 2).copied()
}

impl Record {
    fn read(path: &Path) -> Self {
        let bytes = files::read_own(path).unwrap_or_else(|error| {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!("{}: {error}", path.display());
            }
            Vec::new()
        });
        // None yet
        if bytes.is_empty() {
            return Self::default();
        }
        postcard::from_bytes(&bytes).unwrap_or_else(|error| {
            tracing::warn!("{}: {error}", path.display());
            Self::default()
        })
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let bytes = postcard::to_stdvec(self).map_err(io::Error::other)?;
        let new = path.with_extension("new");
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))?;
        std::fs::write(&new, bytes)?;
        std::fs::rename(new, path)
    }
}

impl Times {
    pub fn learn(&mut self, path: &Path) {
        let record = Record::read(path);
        let Some(whole) = middle(record.boot.iter().map(|boot| boot.whole).collect()) else {
            return;
        };
        let mut all: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
        for (unit, at) in record.boot.iter().flat_map(|boot| &boot.done) {
            all.entry(unit).or_default().push(*at);
        }
        self.whole = whole;
        self.expected = all
            .into_iter()
            // What only happens now and then says nothing about this boot
            .filter(|(_, times)| times.len() * 2 > record.boot.len())
            .filter_map(|(unit, times)| Some((unit.to_owned(), middle(times)?.min(whole))))
            .collect();
        self.expected.sort_by_key(|(_, at)| *at);
    }

    fn clock(&self, now: Duration) -> u64 {
        let waits = self
            .waits_since
            .map_or(Duration::ZERO, |since| now.saturating_sub(since));
        let left = now.saturating_sub(self.waited + waits);
        u64::try_from(left.as_millis()).unwrap_or(u64::MAX)
    }

    /// A question waits for somebody, or doesn't any more.
    pub fn wait(&mut self, waits: bool, now: Duration) {
        match (self.waits_since, waits) {
            (None, true) => self.waits_since = Some(now),
            (Some(since), false) => {
                self.waited += now.saturating_sub(since);
                self.waits_since = None;
            }
            _ => {}
        }
    }

    fn key(&self, unit: &str) -> String {
        if self.in_real_system {
            unit.to_owned()
        } else {
            format!("initrd/{unit}")
        }
    }

    /// Something is done. Only what the login screen waited for goes into the record. Whether it did may not be known yet
    /// for what ends right after the list of jobs came, but the bar must not wait for that either.
    pub fn done(&mut self, unit: &str, needed: bool, now: Duration) {
        let key = self.key(unit);
        if needed {
            self.done.insert(key.clone(), self.clock(now));
        }
        self.ended.insert(key);
    }

    /// The real system has begun, with these jobs. What isn't among them doesn't happen this time.
    pub fn real_system(&mut self, jobs: &HashSet<&str>) {
        self.in_real_system = true;
        self.expected
            .retain(|(unit, _)| jobs.contains(unit.as_str()));
    }

    /// In thousandths, and what is left. Never goes back, and never past something that isn't done.
    pub fn progress(&mut self, now: Duration) -> Option<(u16, Duration)> {
        if self.whole == 0 {
            return None;
        }
        let clock = self.clock(now);
        let open = self
            .expected
            .iter()
            .position(|(u, _)| !self.ended.contains(u));
        let time = |index: usize| self.expected.get(index).map(|(_, at)| *at);
        let next = open.and_then(time).unwrap_or(self.whole);
        let last = match open {
            Some(open) => open.checked_sub(1).and_then(time),
            None => time(self.expected.len().wrapping_sub(1)),
        };
        let moved = self.position + clock.saturating_sub(self.moved);
        self.moved = clock;
        // First up to what is done, then the end, so that it stays below if they are in another order than expected
        self.position = moved.max(last.unwrap_or(0)).min(next).max(self.position);
        let part = u16::try_from(self.position * 1000 / self.whole).unwrap_or(1000);
        let left = Duration::from_millis(self.whole.saturating_sub(self.position));
        Some((part.min(1000), left))
    }

    /// The login screen is there.
    pub fn save(&self, path: &Path, now: Duration) -> io::Result<()> {
        let mut record = Record::read(path);
        record.boot.push(Past {
            whole: self.clock(now),
            done: self.done.clone(),
        });
        let old = record.boot.len().saturating_sub(KEPT);
        record.boot.drain(..old);
        record.write(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    struct File(std::path::PathBuf);

    impl File {
        fn new(name: &str) -> Self {
            let name = format!("greetlock-times-{name}-{}", std::process::id());
            Self(std::env::temp_dir().join(name).join("boots"))
        }
    }

    impl Drop for File {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    /// The disk after 1 s, the root after 2 s, a service after 4 s, the login screen after 5 s.
    fn boot(times: &mut Times, slower: u64) {
        times.done("disk", true, at(1000 + slower));
        times.wait(true, at(1500 + slower));
        // Somebody looks for their glasses
        times.wait(false, at(9500 + slower));
        times.done("root", true, at(10_000 + slower));
        times.real_system(&HashSet::from(["service", "login"]));
        times.done("service", true, at(12_000 + slower));
    }

    #[test]
    fn learns_from_the_last_boots() {
        let file = File::new("learns");
        for slower in [90_000, 0, 700, 100, 300, 200] {
            let mut times = Times::default();
            times.learn(&file.0);
            boot(&mut times, slower);
            times.save(&file.0, at(13_000 + slower)).unwrap();
        }
        assert_eq!(Record::read(&file.0).boot.len(), KEPT);
        let mut times = Times::default();
        times.learn(&file.0);
        assert_eq!(times.whole, 5200);
        let expected: Vec<_> = times
            .expected
            .iter()
            .map(|(u, t)| (u.as_str(), *t))
            .collect();
        assert_eq!(
            expected,
            [
                ("initrd/disk", 1200),
                ("initrd/root", 2200),
                ("service", 4200)
            ]
        );
    }

    #[test]
    fn the_bar_waits_and_never_goes_back() {
        let file = File::new("waits");
        let mut times = Times::default();
        assert_eq!(times.progress(at(100)), None, "nothing is made up");
        boot(&mut times, 0);
        times.save(&file.0, at(13_000)).unwrap();

        let mut times = Times::default();
        times.learn(&file.0);
        let left = |times: &mut Times, now| times.progress(at(now)).unwrap().1.as_millis();
        assert_eq!(left(&mut times, 400), 4600);
        // The disk isn't there yet, so it isn't further than that
        assert_eq!(left(&mut times, 1400), 4000);
        times.done("disk", true, at(1500));
        assert_eq!(left(&mut times, 1700), 3700);
        times.wait(true, at(1700));
        assert_eq!(left(&mut times, 60_000), 3700);
        times.wait(false, at(60_000));
        // Sooner than usual: it jumps there
        times.done("root", true, at(60_100));
        assert_eq!(left(&mut times, 60_100), 3000);
        times.real_system(&HashSet::from(["login"]));
        // The service doesn't start this time, and only the login screen is missing
        assert_eq!(left(&mut times, 61_100), 2000);
        assert_eq!(left(&mut times, 99_000), 0);
        assert_eq!(times.progress(at(99_000)).unwrap().0, 1000);
    }

    #[test]
    fn another_order() {
        let mut times = Times {
            expected: [("a", 1000), ("b", 2000), ("c", 3000)]
                .map(|(unit, at)| (unit.to_owned(), at))
                .into(),
            whole: 4000,
            in_real_system: true,
            ..Times::default()
        };
        times.done("b", true, at(900));
        assert_eq!(times.progress(at(900)).unwrap().1, at(3100));
        // Everything waits for a
        assert_eq!(times.progress(at(5000)).unwrap().1, at(3000));
        times.done("a", true, at(5000));
        assert_eq!(times.progress(at(5000)).unwrap().1, at(2000));
    }

    #[test]
    fn what_ends_before_it_is_known_to_be_needed() {
        let mut times = Times {
            expected: vec![("a".into(), 1000)],
            whole: 4000,
            in_real_system: true,
            ..Times::default()
        };
        times.done("a", false, at(900));
        assert_eq!(times.progress(at(3000)).unwrap().1, at(1000));
        assert!(times.done.is_empty(), "it isn't in the record");
    }

    #[test]
    fn a_broken_file_is_no_record() {
        let file = File::new("broken");
        std::fs::create_dir_all(file.0.parent().unwrap()).unwrap();
        std::fs::write(&file.0, [0xff; 16]).unwrap();
        let mut times = Times::default();
        times.learn(&file.0);
        assert_eq!(times.progress(at(1)), None);
        times.save(&file.0, at(5)).unwrap();
        assert_eq!(Record::read(&file.0).boot.len(), 1);
    }
}
