//! The table, and whether everything in it is within its budget.

use std::fmt::Write as _;
use std::io::Write as _;
use std::time::Duration;

use crate::machine::{self, Clock};
use crate::{FRAME, is_trial};

/// One frame.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// Until the thread that draws can do something else
    pub cpu: Duration,
    /// Until the picture is there, which includes the GPU
    pub all: Duration,
}

impl From<Duration> for Sample {
    /// Without a GPU.
    fn from(all: Duration) -> Self {
        Self { cpu: all, all }
    }
}

/// The one of `part` of them that is the slowest.
fn quantile(sorted: &[Duration], part: f64) -> Duration {
    let last = sorted.len() - 1;
    sorted[((last as f64) * part).ceil() as usize]
}

fn milliseconds(time: Duration) -> String {
    format!("{:.2}", time.as_secs_f64() * 1000.0)
}

/// How long something may take.
#[derive(Debug, Clone, Copy)]
pub enum Limit {
    /// Each time
    Always(Duration),
    /// More than half of the times. For what takes much less than the machine now and then does something else for
    Usually(Duration),
}

pub struct Report {
    over: Vec<String>,
    json: Option<std::fs::File>,
    only: Option<String>,
}

impl Report {
    /// `GREETLOCK_BENCH_ONLY`: the cases with this in their name. `GREETLOCK_BENCH_JSON`: a file that gets a line for each.
    #[must_use]
    pub fn new(title: &str) -> Self {
        let file = |path| {
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true).open(path)
        };
        let report = Self {
            over: Vec::new(),
            json: std::env::var_os("GREETLOCK_BENCH_JSON").map(|path| file(path).expect("a file")),
            only: std::env::var("GREETLOCK_BENCH_ONLY").ok(),
        };
        print(&format!("\n{title}\n{}\n\n", machine::describe()));
        print(&format!(
            "{:58} {:>6} {:>7} {:>7} {:>7} {:>7} {:>7}  {:>5}\n",
            "milliseconds", "frames", "CPU", "median", "p99", "most", "budget", "MHz"
        ));
        report
    }

    #[must_use]
    pub fn wants(&self, name: &str) -> bool {
        self.only.as_ref().is_none_or(|only| name.contains(only))
    }

    /// Whether there may be one that starts like this.
    #[must_use]
    pub fn wants_any(&self, start: &str) -> bool {
        let only = self.only.as_ref();
        only.is_none_or(|only| only.contains(start) || start.contains(only))
    }

    /// Measures a case that has to fit into a frame.
    pub fn frame(&mut self, name: &str, measure: impl FnOnce() -> Vec<Sample>) {
        self.case(name, Some(FRAME), measure);
    }

    /// Without a budget: one that can't fit in there, and holds up nobody.
    pub fn case(
        &mut self,
        name: &str,
        budget: Option<Duration>,
        measure: impl FnOnce() -> Vec<Sample>,
    ) {
        self.limited(name, budget.map(Limit::Always), measure);
    }

    pub fn limited(
        &mut self,
        name: &str,
        limit: Option<Limit>,
        measure: impl FnOnce() -> Vec<Sample>,
    ) {
        if !self.wants(name) {
            return;
        }
        let clock = Clock::watch();
        let samples = measure();
        let clock = clock.median();
        assert!(!samples.is_empty(), "{name}: nothing was drawn");
        let sorted = |part: fn(&Sample) -> Duration| {
            let mut times: Vec<_> = samples.iter().map(part).collect();
            times.sort_unstable();
            times
        };
        let (cpu, all) = (sorted(|s| s.cpu), sorted(|s| s.all));
        let most = quantile(&all, 1.0);
        let (budget, counts) = match limit {
            Some(Limit::Usually(budget)) => (Some(budget), quantile(&all, 0.5)),
            Some(Limit::Always(budget)) => (Some(budget), most),
            None => (None, most),
        };
        let mut line = format!("{name:58} {:6}", all.len());
        for time in [
            quantile(&cpu, 0.5),
            quantile(&all, 0.5),
            quantile(&all, 0.99),
            most,
        ] {
            let _ = write!(line, " {:>7}", milliseconds(time));
        }
        let _ = write!(line, " {:>7}", budget.map_or("-".into(), milliseconds));
        let _ = write!(
            line,
            "  {:>5}",
            clock.map_or("-".into(), |clock| clock.to_string())
        );
        if let Some(budget) = budget.filter(|_| !is_trial()) {
            if counts > budget {
                line += "  OVER";
                self.over.push(name.into());
            } else if counts > budget / 2 {
                line += "  more than half";
            }
        }
        print(&(line + "\n"));
        if let Some(json) = &mut self.json {
            let list = |times: &[Duration]| {
                let times = times.iter().map(|t| t.as_micros().to_string());
                times.collect::<Vec<_>>().join(",")
            };
            let (cpu, all) = (list(&cpu), list(&all));
            let clock = clock.unwrap_or(0);
            let line = format!(r#"{{"case":"{name}","mhz":{clock},"cpu":[{cpu}],"all":[{all}]}}"#);
            writeln!(json, "{line}").expect("a line in the file");
        }
    }

    /// Ends the benchmark with an error if something took too long.
    pub fn end(self) {
        if is_trial() {
            return print("\nonly a trial, the times mean nothing\n");
        }
        assert!(
            self.over.is_empty(),
            "longer than the budget: {:#?}",
            self.over
        );
    }
}

/// `print!` would be kept back by the test harness.
fn print(text: &str) {
    let mut out = std::io::stdout();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}
