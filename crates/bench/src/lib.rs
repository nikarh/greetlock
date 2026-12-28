//! What the benchmarks have in common, see `mise run bench`: measuring and comparing with a budget, and a stand-in for the
//! compositor. Not part of what gets installed.
#![forbid(unsafe_code)]
// It may end when something isn't as expected
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::missing_panics_doc,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod machine;
mod report;
mod stub;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use report::{Limit, Report, Sample};
pub use stub::{CAPS_LOCK, Commit, Copies, Flips, Locks, Output, Stub};

/// A frame at 90 Hz.
pub const FRAME: Duration = Duration::from_micros(11_111);
/// The address that `mise run bench` sets for both buses. There is nobody.
pub const NO_BUS: &str = "unix:path=/dev/null/nobody";

/// Only a few rounds of everything and no limits: whether it still works, for machines that are slow or have no GPU.
#[must_use]
pub fn is_trial() -> bool {
    std::env::var_os("GREETLOCK_BENCH_TRIAL").is_some_and(|value| !value.is_empty())
}

/// The log of the program, with `RUST_LOG`.
fn log() {
    let level = std::env::var("RUST_LOG").ok().and_then(|l| l.parse().ok());
    let level = level.unwrap_or(tracing_subscriber::filter::LevelFilter::ERROR);
    let log = tracing_subscriber::fmt().with_max_level(level);
    let _ = log
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

/// What leads to the session of whoever runs this. Nothing here may reach that: no compositor, no lock screen that waits,
/// no greetd, and no bus. `mise run bench` takes all of it away.
const SESSION: [&str; 5] = [
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "XDG_RUNTIME_DIR",
    "GREETD_SOCK",
    "XDG_SESSION_ID",
];

/// Ends the benchmark if it could reach the real session, whatever goes wrong later.
pub fn check_environment() {
    log();
    for name in SESSION {
        assert!(
            std::env::var_os(name).is_none(),
            "{name} is set, use `mise run bench`"
        );
    }
    for bus in ["DBUS_SYSTEM_BUS_ADDRESS", "DBUS_SESSION_BUS_ADDRESS"] {
        assert_eq!(
            std::env::var(bus).as_deref(),
            Ok(NO_BUS),
            "use `mise run bench`"
        );
    }
    // The driver keeps the shaders it compiled in files
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
    assert!(
        cache.is_some_and(|cache| cache.ends_with("target/bench/cache")),
        "XDG_CACHE_HOME is somewhere else, use `mise run bench`"
    );
}

/// Where files for the benchmark go.
#[must_use]
pub fn directory() -> PathBuf {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/bench");
    std::fs::create_dir_all(&directory).expect("a directory for the benchmark");
    directory
}

/// A picture with something in it at every size, as a photo has. Made once.
#[must_use]
pub fn picture(name: &str, width: u32, height: u32) -> String {
    let path = directory().join(format!("{name}-{width}x{height}.png"));
    let text = path.to_str().expect("a path in UTF-8").to_owned();
    if path.exists() {
        return text;
    }
    let mut data = Vec::with_capacity(width as usize * height as usize * 3);
    let mut random = 1_u32;
    for y in 0..height {
        for x in 0..width {
            let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let grain = (random >> 28) as f32;
            let wave = (u * 40.0).sin() * (v * 25.0).cos() * 40.0;
            for part in [u * 160.0, v * 160.0, (1.0 - u) * 160.0] {
                data.push((part + wave + grain + 40.0).clamp(0.0, 255.0) as u8);
            }
        }
    }
    // Whole or not there, also when two run at once
    let part = path.with_extension(std::process::id().to_string());
    let file = std::fs::File::create(&part).expect("a file for the picture");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().expect("a PNG");
    writer.write_image_data(&data).expect("a PNG");
    writer.finish().expect("a PNG");
    std::fs::rename(part, &path).expect("a file for the picture");
    text
}
