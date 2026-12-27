//! What the numbers depend on: how fast the CPU and the GPU may run. Only read, never changed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

fn read(path: impl AsRef<Path>) -> Option<String> {
    Some(std::fs::read_to_string(path).ok()?.trim().to_owned())
}

/// Where the driver of an Intel GPU says how fast it runs. `None` with others.
fn gpu(name: &str) -> Option<PathBuf> {
    let cards = std::fs::read_dir("/sys/class/drm").ok()?;
    let mut files = cards.flatten().map(|card| card.path().join(name));
    files.find(|file| file.exists())
}

/// In words, for the head of the table.
pub fn describe() -> String {
    let cpu = "/sys/devices/system/cpu/cpu0/cpufreq";
    let mut parts = Vec::new();
    let mut add = |what: &str, value: Option<String>| {
        parts.extend(value.map(|value| format!("{what} {value}")));
    };
    add(
        "platform profile",
        read("/sys/firmware/acpi/platform_profile"),
    );
    add("governor", read(format!("{cpu}/scaling_governor")));
    let preference = "energy_performance_preference";
    add("preference", read(format!("{cpu}/{preference}")));
    let most = |name| gpu(name).and_then(read);
    add("GPU at most (MHz)", most("gt_max_freq_mhz"));
    add(
        "load",
        read("/proc/loadavg").and_then(|l| Some(l.split(' ').next()?.to_owned())),
    );
    parts.join(", ")
}

/// Looks at the clock of the GPU all the time while something is measured.
pub struct Clock {
    over: Arc<AtomicBool>,
    thread: Option<JoinHandle<Vec<u32>>>,
}

impl Clock {
    pub fn watch() -> Self {
        let over = Arc::new(AtomicBool::new(false));
        let thread = gpu("gt_act_freq_mhz").map(|file| {
            let over = over.clone();
            std::thread::spawn(move || {
                let mut seen = Vec::new();
                while !over.load(Ordering::Relaxed) {
                    // 0 while it sleeps
                    let clock = read(&file).and_then(|clock| clock.parse::<u32>().ok());
                    seen.extend(clock.filter(|clock| *clock > 0));
                    std::thread::sleep(Duration::from_millis(7));
                }
                seen
            })
        });
        Self { over, thread }
    }

    /// What it was most of the time, in MHz.
    pub fn median(mut self) -> Option<u32> {
        self.over.store(true, Ordering::Relaxed);
        let mut seen = self.thread.take()?.join().ok()?;
        seen.sort_unstable();
        seen.get(seen.len() / 2).copied()
    }
}
