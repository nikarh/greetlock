//! Colors and the like, as they are written in a config.

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// `#rrggbb` or `#rrggbbaa`, in parts of one, not premultiplied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !hex.is_ascii() || !matches!(hex.len(), 6 | 8) {
            return None;
        }
        let channel = |i: usize| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok();
        let alpha = if hex.len() == 8 { channel(3)? } else { 255 };
        Some(Self::new(channel(0)?, channel(1)?, channel(2)?, alpha))
    }

    #[must_use]
    pub fn fade(self, opacity: f32) -> Self {
        Self {
            a: self.a * opacity,
            ..self
        }
    }

    #[must_use]
    pub fn mix(self, other: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
            a: mix(self.a, other.a),
        }
    }
}

impl Serialize for Color {
    /// Only for the compiled form
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (self.r, self.g, self.b, self.a).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if !deserializer.is_human_readable() {
            let (r, g, b, a) = Deserialize::deserialize(deserializer)?;
            return Ok(Self { r, g, b, a });
        }
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            de::Error::invalid_value(
                de::Unexpected::Str(&text),
                &"a color like \"#282a36\" or \"#282a36cc\"",
            )
        })
    }
}

/// One color, or several with the angle they run at, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gradient {
    /// Those after `count` are always the same
    colors: [Color; Self::MAX],
    count: usize,
    pub angle: f32,
}

impl Gradient {
    pub const MAX: usize = 8;

    /// The first eight of them.
    #[must_use]
    pub fn new(colors: impl IntoIterator<Item = Color>, angle: f32) -> Self {
        let mut gradient = Self {
            colors: [Color::new(0, 0, 0, 0); Self::MAX],
            count: 0,
            angle,
        };
        for (place, color) in gradient.colors.iter_mut().zip(colors) {
            *place = color;
            gradient.count += 1;
        }
        gradient
    }

    #[must_use]
    pub fn solid(color: Color) -> Self {
        Self::new([color], 0.0)
    }

    #[must_use]
    pub fn colors(&self) -> &[Color] {
        self.colors.get(..self.count).unwrap_or_default()
    }

    #[must_use]
    pub fn fade(mut self, opacity: f32) -> Self {
        self.colors = self.colors.map(|color| color.fade(opacity));
        self
    }

    #[must_use]
    pub fn first(&self) -> Color {
        self.colors[0]
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn at(&self, position: f32) -> Color {
        let last = self.count.saturating_sub(1);
        let scaled = position * last as f32;
        let index = (scaled as usize).min(last);
        let colors = self.colors();
        let from = colors.get(index).copied().unwrap_or_else(|| self.first());
        let to = colors.get(index + 1).copied().unwrap_or(from);
        from.mix(to, scaled - index as f32)
    }

    #[allow(clippy::cast_precision_loss)]
    #[must_use]
    pub fn mix(&self, other: &Self, t: f32) -> Self {
        if t <= 0.0 || self == other {
            return *self;
        }
        if t >= 1.0 {
            return *other;
        }
        let stops = match (self.count, other.count) {
            (a, b) if a == b => a,
            _ => Self::MAX,
        };
        let position = |i: usize| {
            if stops > 1 {
                i as f32 / (stops - 1) as f32
            } else {
                0.0
            }
        };
        Self::new(
            (0..stops).map(|i| self.at(position(i)).mix(other.at(position(i)), t)),
            self.angle + (other.angle - self.angle) * t,
        )
    }
}

impl Serialize for Gradient {
    /// Only for the compiled form
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (self.colors, self.count, self.angle).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Gradient {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(
            untagged,
            expecting = "a color, or { colors = [...], angle = degrees } with up to 8 colors"
        )]
        enum Repr {
            One(Color),
            Many {
                colors: Vec<Color>,
                #[serde(default)]
                angle: f32,
            },
        }
        if !deserializer.is_human_readable() {
            let (colors, count, angle) = Deserialize::deserialize(deserializer)?;
            return Ok(Self {
                colors,
                count,
                angle,
            });
        }
        match Repr::deserialize(deserializer)? {
            Repr::One(color) => Ok(Self::solid(color)),
            Repr::Many { colors, angle } if (1..=Self::MAX).contains(&colors.len()) => {
                Ok(Self::new(colors, angle))
            }
            Repr::Many { colors, .. } => {
                Err(de::Error::invalid_length(colors.len(), &"1 to 8 colors"))
            }
        }
    }
}

/// A light that fades to nothing towards its edge.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Glow {
    pub color: Color,
    /// Its middle, from the top left corner in percent
    pub x: f32,
    pub y: f32,
    /// How far it reaches, in percent of the width
    pub size: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Blur {
    /// More of them blur wider. 0: no blur
    pub passes: u32,
    pub size: f32,
    pub noise: f32,
    pub contrast: f32,
    pub brightness: f32,
    pub vibrancy: f32,
    pub vibrancy_darkness: f32,
}

impl Default for Blur {
    fn default() -> Self {
        Self {
            passes: 3,
            size: 8.0,
            noise: 0.0117,
            contrast: 0.8917,
            brightness: 0.8172,
            vibrancy: 0.1686,
            vibrancy_darkness: 0.05,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradients() {
        let from = |colors: &str| {
            let text = format!("{{ \"colors\": {colors}, \"angle\": 45 }}");
            serde_json::from_str::<Gradient>(&text)
        };
        let gradient = from("[\"#000000\", \"#ffffff\"]").unwrap();
        assert!((gradient.at(0.5).r - 0.5).abs() < 0.01);
        let mixed = gradient.mix(&Gradient::solid(Color::new(255, 0, 0, 255)), 0.5);
        assert_eq!(mixed.colors().len(), Gradient::MAX);
        assert!((mixed.colors[0].r - 0.5).abs() < 0.01);
        assert!(from("[]").is_err());
        assert!(from(&format!("[{}]", ["\"#000000\""; 9].join(","))).is_err());
    }
}
