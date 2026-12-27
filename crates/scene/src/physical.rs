//! How large things are in reality. The sizes in the config are the same number of centimeters on every display, whatever
//! resolution it has and whatever scale the desktop has for it.
#![allow(clippy::cast_precision_loss)]

use std::collections::BTreeMap;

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

/// The one of the config for this output, or else what fits its size, or else `otherwise`.
#[must_use]
pub fn choose(
    config: &BTreeMap<String, f32>,
    output: &str,
    pixels: (u32, u32),
    millimeters: Option<(u32, u32)>,
    otherwise: f32,
) -> f32 {
    let configured = config.get(output).copied().map(limited);
    configured
        .or_else(|| scale(pixels, millimeters?))
        .unwrap_or(otherwise)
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
        let config = BTreeMap::from([("DP-1".to_owned(), 3.0), ("DP-2".to_owned(), 100.0)]);
        let choose =
            |output, millimeters| choose(&config, output, (2560, 1440), millimeters, 1.5).to_bits();
        assert_eq!(choose("DP-1", Some((597, 336))), 3.0f32.to_bits());
        assert_eq!(choose("DP-2", None), 8.0f32.to_bits());
        assert_eq!(choose("DP-3", None), 1.5f32.to_bits());
        assert_eq!(choose("DP-3", Some((0, 0))), 1.5f32.to_bits());
        assert!(f32::from_bits(choose("DP-3", Some((597, 336)))) < 0.9);
    }
}
