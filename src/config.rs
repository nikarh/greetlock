//! The configuration: one TOML file, `/etc/greetlock/config.toml`, for the lock screen and the login screen.
//!
//! It belongs to root on purpose. What the lock screen shows and runs is not for programs of the user to change.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer};

pub const PATH: &str = "/etc/greetlock/config.toml";
/// Also what is used when the file is missing or broken: a lock screen has to lock.
const BUILT_IN: &str = include_str!("../dist/config.toml");

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("can't read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {message}", path.display())]
    Parse { path: PathBuf, message: String },
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub general: General,
    pub lock: Lock,
    pub greeter: Greeter,
    pub animation: Animations,
    pub background: Vec<Background>,
    pub shape: Vec<Shape>,
    pub image: Vec<Image>,
    pub label: Vec<Label>,
    pub input: Vec<Input>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct General {
    pub font: String,
    pub hide_cursor: bool,
    /// Enter does nothing while nothing was typed
    pub ignore_empty: bool,
    /// Users that are not offered on the login screen or for switching
    pub hidden_users: Vec<String>,
    /// How long a failure is shown, in milliseconds
    pub fail_timeout: u64,
    pub renderer: Renderer,
}

impl Default for General {
    fn default() -> Self {
        Self {
            font: "sans-serif".into(),
            hide_cursor: true,
            ignore_empty: true,
            hidden_users: Vec::new(),
            fail_timeout: 3000,
            renderer: Renderer::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Renderer {
    /// The GPU, or the CPU where that doesn't work
    Auto,
    Gl,
    Cpu,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Lock {
    pub pam_service: String,
    pub fingerprint: bool,
    pub switch_user: bool,
    pub fade: Fade,
}

impl Default for Lock {
    fn default() -> Self {
        Self {
            pam_service: "greetlock".into(),
            fingerprint: false,
            switch_user: true,
            fade: Fade::Capture,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fade {
    /// From and to a picture of the desktop, taken right before locking
    Capture,
    /// The compositor shows the desktop behind a translucent lock screen. Few do, others show black
    Compositor,
    None,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Greeter {
    /// Where the last user and their sessions are remembered
    pub state: PathBuf,
    pub sessions: Vec<PathBuf>,
}

impl Default for Greeter {
    fn default() -> Self {
        Self {
            state: "/var/lib/greetlock/state.toml".into(),
            sessions: vec![
                "/usr/local/share/wayland-sessions".into(),
                "/usr/share/wayland-sessions".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Animations {
    pub fade_in: Animation,
    pub fade_out: Animation,
    /// The fade in of the login screen
    pub greeter_fade_in: Animation,
    pub dots: Animation,
    pub colors: Animation,
}

impl Default for Animations {
    fn default() -> Self {
        let smooth = [0.25, 0.1, 0.25, 1.0];
        Self {
            fade_in: Animation {
                ms: 200,
                curve: [0.2, 0.8, 0.4, 1.0],
            },
            fade_out: Animation {
                ms: 200,
                curve: smooth,
            },
            greeter_fade_in: Animation {
                ms: 600,
                curve: smooth,
            },
            dots: Animation {
                ms: 100,
                curve: smooth,
            },
            colors: Animation {
                ms: 200,
                curve: smooth,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Animation {
    pub ms: u32,
    /// The control points of a cubic Bézier curve, as in CSS
    #[serde(default = "ease")]
    pub curve: [f32; 4],
}

const fn ease() -> [f32; 4] {
    [0.25, 0.1, 0.25, 1.0]
}

/// Where a widget is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Lock,
    Greeter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    #[default]
    Center,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// The distance from the edge or corner it is anchored to. From the center: to the right and down.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Place {
    pub anchor: Anchor,
    pub x: Length,
    pub y: Length,
}

/// Logical pixels, or a part of the output: `12` or `"12%"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    Pixels(f32),
    Percent(f32),
}

impl Default for Length {
    fn default() -> Self {
        Self::Pixels(0.0)
    }
}

impl Length {
    /// In physical pixels.
    pub fn resolve(self, whole: f32, scale: f32) -> f32 {
        match self {
            Self::Pixels(pixels) => pixels * scale,
            Self::Percent(percent) => whole * percent / 100.0,
        }
    }
}

impl<'de> Deserialize<'de> for Length {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LengthVisitor;
        impl Visitor<'_> for LengthVisitor {
            type Value = Length;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a number of pixels or a percentage like \"12%\"")
            }

            #[allow(clippy::cast_precision_loss)]
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Length, E> {
                Ok(Length::Pixels(value as f32))
            }

            #[allow(clippy::cast_possible_truncation)]
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Length, E> {
                Ok(Length::Pixels(value as f32))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Length, E> {
                value
                    .strip_suffix('%')
                    .and_then(|number| number.trim().parse::<f32>().ok())
                    .filter(|number| number.is_finite())
                    .map(Length::Percent)
                    .ok_or_else(|| E::invalid_value(de::Unexpected::Str(value), &self))
            }
        }
        deserializer.deserialize_any(LengthVisitor)
    }
}

/// `#rrggbb` or `#rrggbbaa`, in parts of one, not premultiplied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !hex.is_ascii() || !matches!(hex.len(), 6 | 8) {
            return None;
        }
        let channel = |i: usize| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok();
        let alpha = if hex.len() == 8 { channel(3)? } else { 255 };
        Some(Self::new(channel(0)?, channel(1)?, channel(2)?, alpha))
    }

    pub fn fade(self, opacity: f32) -> Self {
        Self {
            a: self.a * opacity,
            ..self
        }
    }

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

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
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
    fn new(colors: impl IntoIterator<Item = Color>, angle: f32) -> Self {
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

    pub fn solid(color: Color) -> Self {
        Self::new([color], 0.0)
    }

    pub fn colors(&self) -> &[Color] {
        self.colors.get(..self.count).unwrap_or_default()
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Shadow {
    pub size: f32,
    pub color: Color,
    pub x: f32,
    pub y: f32,
}

impl Default for Shadow {
    fn default() -> Self {
        Self {
            size: 6.0,
            color: Color::new(0, 0, 0, 160),
            x: 0.0,
            y: 0.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Background {
    /// The name of an output, or the start of its description
    pub output: Option<String>,
    pub mode: Option<Mode>,
    /// An image, or "screenshot" for the desktop, on the lock screen
    pub path: Option<String>,
    pub color: Color,
    pub blur: Option<Blur>,
    pub z: i32,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            output: None,
            mode: None,
            path: None,
            color: Color::new(17, 17, 17, 255),
            blur: None,
            z: -100,
        }
    }
}

pub const SCREENSHOT: &str = "screenshot";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Shape {
    pub output: Option<String>,
    pub mode: Option<Mode>,
    pub at: Place,
    pub width: Length,
    pub height: Length,
    pub color: Color,
    pub radius: Radius,
    pub border: f32,
    pub border_color: Gradient,
    pub shadow: Option<Shadow>,
    pub on_click: Option<Action>,
    pub z: i32,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            output: None,
            mode: None,
            at: Place::default(),
            width: Length::Pixels(100.0),
            height: Length::Pixels(100.0),
            color: Color::new(17, 17, 17, 255),
            radius: Radius::default(),
            border: 0.0,
            border_color: Gradient::solid(Color::new(255, 255, 255, 255)),
            shadow: None,
            on_click: None,
            z: -50,
        }
    }
}

/// Logical pixels, or `"round"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Radius {
    Pixels(f32),
    Round,
}

impl Default for Radius {
    fn default() -> Self {
        Self::Pixels(0.0)
    }
}

impl Radius {
    pub fn resolve(self, width: f32, height: f32, scale: f32) -> f32 {
        let most = width.min(height) / 2.0;
        match self {
            Self::Pixels(pixels) => (pixels * scale).clamp(0.0, most.max(0.0)),
            Self::Round => most,
        }
    }
}

impl<'de> Deserialize<'de> for Radius {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged, expecting = "a number of pixels or \"round\"")]
        enum Repr {
            Pixels(f32),
            Word(String),
        }
        match Repr::deserialize(deserializer)? {
            Repr::Pixels(pixels) => Ok(Self::Pixels(pixels)),
            Repr::Word(word) if word == "round" => Ok(Self::Round),
            Repr::Word(word) => Err(de::Error::invalid_value(
                de::Unexpected::Str(&word),
                &"a number of pixels or \"round\"",
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Image {
    pub output: Option<String>,
    pub mode: Option<Mode>,
    pub at: Place,
    pub path: String,
    /// The shorter side
    pub size: f32,
    pub radius: Radius,
    pub border: f32,
    pub border_color: Gradient,
    pub shadow: Option<Shadow>,
    pub on_click: Option<Action>,
    pub z: i32,
}

impl Default for Image {
    fn default() -> Self {
        Self {
            output: None,
            mode: None,
            at: Place::default(),
            path: String::new(),
            size: 150.0,
            radius: Radius::Round,
            border: 4.0,
            border_color: Gradient::solid(Color::new(221, 221, 221, 255)),
            shadow: None,
            on_click: None,
            z: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Label {
    pub output: Option<String>,
    pub mode: Option<Mode>,
    pub at: Place,
    /// With variables, see `crate::template`
    pub text: String,
    /// Shows what a program prints instead of `text`
    pub command: Vec<String>,
    /// How often to run it, in seconds. 0: once
    pub interval: u64,
    pub font: Option<String>,
    pub size: f32,
    pub weight: u16,
    pub color: Color,
    pub align: Align,
    pub shadow: Option<Shadow>,
    pub on_click: Option<Action>,
    pub z: i32,
}

impl Default for Label {
    fn default() -> Self {
        Self {
            output: None,
            mode: None,
            at: Place::default(),
            text: String::new(),
            command: Vec::new(),
            interval: 0,
            font: None,
            size: 20.0,
            weight: 400,
            color: Color::new(255, 255, 255, 255),
            align: Align::Center,
            shadow: None,
            on_click: None,
            z: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Input {
    pub output: Option<String>,
    pub mode: Option<Mode>,
    pub at: Place,
    pub width: Length,
    pub height: Length,
    pub radius: Radius,
    pub border: f32,
    pub color: Color,
    pub border_color: Gradient,
    pub check_color: Gradient,
    pub fail_color: Gradient,
    pub caps_color: Option<Gradient>,
    pub text_color: Color,
    pub font: Option<String>,
    pub font_size: f32,
    pub weight: u16,
    /// Shown while nothing was typed. A question of PAM or greetd, such as for a one-time code, replaces it
    pub placeholder: String,
    pub check_text: String,
    pub fail_text: String,
    /// Shown for a user who gets switched to instead of asked for a password here
    pub switch_text: String,
    /// The diameter of a dot, in parts of the height
    pub dot_size: f32,
    /// The space between dots, in parts of a dot
    pub dot_spacing: f32,
    /// Don't show how many characters were typed: the border changes its color instead
    pub hide_length: bool,
    pub shadow: Option<Shadow>,
    pub z: i32,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            output: None,
            mode: None,
            at: Place::default(),
            width: Length::Pixels(400.0),
            height: Length::Pixels(60.0),
            radius: Radius::Round,
            border: 3.0,
            color: Color::new(40, 42, 54, 204),
            border_color: Gradient::solid(Color::new(248, 248, 242, 51)),
            check_color: Gradient::solid(Color::new(189, 147, 249, 255)),
            fail_color: Gradient::solid(Color::new(255, 85, 85, 255)),
            caps_color: Some(Gradient::solid(Color::new(255, 184, 108, 255))),
            text_color: Color::new(248, 248, 242, 217),
            font: None,
            font_size: 20.0,
            weight: 400,
            placeholder: "Password".into(),
            check_text: String::new(),
            fail_text: "{error}".into(),
            switch_text: "Enter to switch to {name}".into(),
            dot_size: 0.22,
            dot_spacing: 0.35,
            hide_length: false,
            shadow: None,
            z: 0,
        }
    }
}

/// What a click or tap on a widget does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    NextUser,
    PreviousUser,
    NextSession,
    PreviousSession,
    Suspend,
    Reboot,
    PowerOff,
}

impl Config {
    pub fn parse(text: &str, path: &Path) -> Result<Self, Error> {
        toml::from_str(text).map_err(|e| Error::Parse {
            path: path.into(),
            message: e.to_string(),
        })
    }

    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Read {
            path: path.into(),
            source,
        })?;
        Self::parse(&text, path)
    }

    /// The one it comes with.
    pub fn built_in() -> Self {
        Self::parse(BUILT_IN, Path::new("built-in")).unwrap_or_default()
    }

    /// Never fails: with a broken file it locks with the look it comes with.
    pub fn load_or_built_in(path: &Path) -> Self {
        Self::load(path).unwrap_or_else(|error| {
            tracing::error!("{error}");
            tracing::warn!("using the built-in config");
            Self::built_in()
        })
    }

    /// Images that aren't there.
    pub fn missing_files(&self) -> Vec<&str> {
        let backgrounds = self.background.iter().filter_map(|b| b.path.as_deref());
        let images = self.image.iter().map(|i| i.path.as_str());
        backgrounds
            .filter(|path| *path != SCREENSHOT)
            .chain(images)
            // One per user, and not everybody has to have one
            .filter(|path| !path.contains("{user}") && !path.starts_with("~/"))
            .filter(|path| !Path::new(path).exists())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, String> {
        Config::parse(text, Path::new("test.toml")).map_err(|e| e.to_string())
    }

    #[test]
    fn built_in_config_is_valid_and_can_be_typed_into() {
        let config = parse(BUILT_IN).unwrap();
        assert!(!config.background.is_empty());
        for mode in [Mode::Lock, Mode::Greeter] {
            assert!(
                config
                    .input
                    .iter()
                    .any(|i| i.output.is_none() && i.mode.is_none_or(|m| m == mode)),
                "a password field in {mode:?}"
            );
        }
    }

    #[test]
    fn typos_are_errors_with_their_line() {
        let error = parse("[general]\nhide_cursor = true\n\n[[label]]\ncolour = \"#ffffff\"\n")
            .unwrap_err();
        assert!(error.contains("line 5"), "{error}");
        assert!(error.contains("colour"), "{error}");
    }

    #[test]
    fn colors() {
        assert_eq!(Color::parse("#ff0000"), Some(Color::new(255, 0, 0, 255)));
        assert_eq!(Color::parse("#00ff0080"), Some(Color::new(0, 255, 0, 128)));
        for wrong in ["", "#", "ff0000", "#ff00", "#gg0000", "#ff00000", "#€€"] {
            assert_eq!(Color::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn lengths() {
        let config =
            parse("[[shape]]\nwidth = \"50%\"\nheight = 20\nat = { x = 1.5, y = \"-5%\" }")
                .unwrap();
        let shape = &config.shape[0];
        assert!((shape.width.resolve(1000.0, 2.0) - 500.0).abs() < f32::EPSILON);
        assert!((shape.height.resolve(1000.0, 2.0) - 40.0).abs() < f32::EPSILON);
        assert_eq!(shape.at.y, Length::Percent(-5.0));
        assert!(parse("[[shape]]\nwidth = \"50\"").is_err());
        assert!(parse("[[shape]]\nwidth = \"NaN%\"").is_err());
    }

    #[test]
    fn gradients() {
        let config =
            parse("[[input]]\nborder_color = { colors = [\"#000000\", \"#ffffff\"], angle = 45 }")
                .unwrap();
        let gradient = &config.input[0].border_color;
        assert!((gradient.at(0.5).r - 0.5).abs() < 0.01);
        let mixed = gradient.mix(&Gradient::solid(Color::new(255, 0, 0, 255)), 0.5);
        assert_eq!(mixed.colors().len(), Gradient::MAX);
        assert!((mixed.colors[0].r - 0.5).abs() < 0.01);
        assert!(parse("[[input]]\nborder_color = { colors = [] }").is_err());
    }

    #[test]
    fn missing_file_falls_back() {
        let config = Config::load_or_built_in(Path::new("/nonexistent/greetlock.toml"));
        assert!(!config.input.is_empty());
    }
}
