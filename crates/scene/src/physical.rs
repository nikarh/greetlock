//! How large things are in reality. The sizes in the config are the same number of centimeters on every display, whatever
//! resolution it has and whatever scale the desktop has for it.
#![allow(clippy::cast_precision_loss)]

use crate::config::{General, Sizes};
use crate::scene::OutputName;

/// One of the config's sizes, in millimeters.
const UNIT: f32 = 0.2;
/// Some displays say their shape instead of their size.
const SHAPES: [(u32, u32); 3] = [(16, 9), (160, 90), (160, 100)];

/// Pixels for one of the config's sizes, on a display that says how many millimeters it has. `None` if it doesn't, or
/// something that can't be true.
#[must_use]
pub fn scale(pixels: (u32, u32), millimeters: (u32, u32)) -> Option<f32> {
    // One of them may be as the panel is made, and the other as it is looked at
    let sorted = |(a, b): (u32, u32)| (a.max(b), a.min(b));
    let (pixels, millimeters) = (sorted(pixels), sorted(millimeters));
    if pixels.1 == 0 || millimeters.1 < 50 || SHAPES.contains(&millimeters) {
        return None;
    }
    let pitch = |pixels: u32, millimeters: u32| millimeters as f32 / pixels as f32;
    // A picture of another shape than the display has black bars, and fills it only in one direction
    let pitch = pitch(pixels.0, millimeters.0).min(pitch(pixels.1, millimeters.1));
    Some(limited(UNIT / pitch))
}

/// How many of the config's sizes the shorter side of a display has if it is one with 27 inches, which has 336 mm.
const SIDE: f32 = 336.0 / UNIT;

/// Pixels for one of the config's sizes if they are parts of the display. On one with 27 inches they are as large as the
/// others.
fn part(pixels: (u32, u32)) -> f32 {
    pixels.0.min(pixels.1) as f32 / SIDE
}

/// How much larger things are in comparison with the display than they are on one with 27 inches. No less than 1, as a
/// shader has nothing around the picture that it draws.
#[must_use]
pub fn zoomed(pixels: (f32, f32), scale: f32) -> f32 {
    (scale * SIDE / pixels.0.min(pixels.1).max(1.0)).clamp(1.0, 16.0)
}

/// Whether the size of things is known, and not a guess.
#[must_use]
pub fn is_known(
    config: &General,
    output: &OutputName,
    pixels: (u32, u32),
    millimeters: Option<(u32, u32)>,
) -> bool {
    config.sizes == Sizes::Screen
        || configured(config, output).is_some()
        || millimeters.is_some_and(|millimeters| scale(pixels, millimeters).is_some())
}

/// The one of the config for this display.
#[must_use]
pub fn configured(config: &General, output: &OutputName) -> Option<f32> {
    let mut all = config.scale.iter();
    let own = all.find(|(name, _)| output.is_monitor(name));
    own.map(|(_, scale)| limited(*scale))
}

/// The one of the config for this display, or else what fits its size, or else `otherwise`, both with the config's zoom.
#[must_use]
pub fn choose(
    config: &General,
    output: &OutputName,
    pixels: (u32, u32),
    millimeters: Option<(u32, u32)>,
    otherwise: f32,
) -> f32 {
    configured(config, output).unwrap_or_else(|| {
        let fits = match config.sizes {
            Sizes::Physical => millimeters.and_then(|millimeters| scale(pixels, millimeters)),
            Sizes::Screen => Some(part(pixels)),
        };
        limited(fits.unwrap_or(otherwise) * config.zoom())
    })
}

fn limited(scale: f32) -> f32 {
    scale.clamp(0.5, 8.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_in_reality() {
        for (pixels, millimeters) in [
            // A laptop, a monitor, a small and a large 4K display, a laptop with few pixels
            ((2560, 1600), (312, 195)),
            ((2560, 1440), (597, 336)),
            ((3840, 2160), (344, 194)),
            ((3840, 2160), (697, 392)),
            ((1920, 1200), (302, 189)),
            // On its side, and one that says so only for one of them
            ((1600, 2560), (195, 312)),
            ((1600, 2560), (312, 195)),
        ] {
            let scale = scale(pixels, millimeters).unwrap();
            // The field of dist/config.toml
            let across = 500.0 * scale;
            let pitch = millimeters.0.max(millimeters.1) as f32 / pixels.0.max(pixels.1) as f32;
            assert!(
                (across * pitch - 100.0).abs() < 1.0,
                "{pixels:?} {millimeters:?}: {} mm",
                across * pitch
            );
        }
    }

    #[test]
    fn the_same_part_of_every_display() {
        let config = General {
            sizes: Sizes::Screen,
            zoom: 1.5,
            ..General::default()
        };
        let output = OutputName::default();
        // The size in millimeters doesn't count, and neither does which side is up
        for pixels in [(2560, 1600), (1600, 2560), (3440, 1440), (1920, 1080)] {
            for millimeters in [None, Some((312, 195))] {
                let scale = choose(&config, &output, pixels, millimeters, 1.0);
                let side = pixels.0.min(pixels.1) as f32;
                assert!((scale * 1680.0 / side - 1.5).abs() < 0.001, "{pixels:?}");
                let zoomed = zoomed((pixels.0 as f32, pixels.1 as f32), scale);
                assert!((zoomed - 1.5).abs() < 0.001, "{zoomed}");
                assert!(is_known(&config, &output, pixels, millimeters));
            }
        }
        assert!(!is_known(&General::default(), &output, (1920, 1080), None));
        // There is nothing to show around the picture
        assert!((zoomed((3840.0, 2160.0), 0.5) - 1.0).abs() < 0.001);
    }

    #[test]
    fn black_bars() {
        // 16:9 on a display with 16:10 is as wide as it
        let whole = scale((2560, 1600), (320, 200)).unwrap();
        let barred = scale((1920, 1080), (320, 200)).unwrap();
        assert!((barred / whole - 0.75).abs() < 0.001, "{whole} {barred}");
    }

    #[test]
    fn who_does_not_know() {
        for millimeters in [(0, 0), (16, 9), (160, 90), (600, 0)] {
            assert_eq!(scale((3840, 2160), millimeters), None);
        }
        let config = |zoom| General {
            zoom,
            scale: [("GSM LG ULTRAWIDE".into(), 3.0), ("DP-2".into(), 100.0)].into(),
            ..General::default()
        };
        let choose = |zoom, name: &str, monitor: &str, millimeters| {
            let output = OutputName {
                name: name.into(),
                monitor: monitor.into(),
                ..OutputName::default()
            };
            choose(&config(zoom), &output, (2560, 1440), millimeters, 1.5)
        };
        let same = |a: f32, b: f32| assert!((a - b).abs() < 0.001, "{a} {b}");
        let size = Some((597, 336));
        // Wherever it is plugged in, and nothing else that is plugged in there
        same(choose(1.0, "DP-1", "GSM LG ULTRAWIDE #12", size), 3.0);
        same(choose(1.0, "DP-2", "GSM LG ULTRAWIDE #12", size), 3.0);
        same(choose(1.0, "DP-2", "DEL U2720Q", size), 0.857);
        // Only one that doesn't say who it is goes by its output
        same(choose(1.0, "DP-2", "", size), 8.0);
        same(choose(1.0, "DP-3", "", None), 1.5);
        same(choose(1.0, "DP-3", "", Some((0, 0))), 1.5);
        // Not what somebody has chosen for this display
        same(choose(1.2, "DP-1", "GSM LG ULTRAWIDE", size), 3.0);
        same(choose(1.2, "DP-1", "DEL U2720Q", size), 1.029);
        same(choose(1.2, "DP-3", "", None), 1.8);
        same(choose(f32::NAN, "DP-3", "", None), 1.5);
        same(choose(1000.0, "DP-3", "", None), 6.0);
    }
}
