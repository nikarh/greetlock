//! The configuration: one TOML file, `/etc/greetlock/config.toml`, for the lock screen and the login screen.
//!
//! It belongs to root on purpose. What the lock screen shows and runs is not for programs of the user to change.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use greetlock_render::Shader;
use serde::de::{self, IntoDeserializer, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use greetlock_render::icon::Icon;
pub use greetlock_render::style::{Align, Blur, Color, Glow, Gradient};

pub const PATH: &str = "/etc/greetlock/config.toml";
/// Also what is used when the file is missing or broken: a lock screen has to lock.
const BUILT_IN: &str = include_str!("../../../dist/config.toml");
/// By the name that `theme` has for them. Others are files.
const THEMES: [(&str, &str); 11] = [
    ("arcade", include_str!("../../../dist/themes/arcade.toml")),
    ("aurora", AURORA),
    // The one it comes with, in configs from before that had a name
    ("default", AURORA),
    ("dunes", include_str!("../../../dist/themes/dunes.toml")),
    ("dusk", include_str!("../../../dist/themes/dusk.toml")),
    ("ink", include_str!("../../../dist/themes/ink.toml")),
    ("lagoon", include_str!("../../../dist/themes/lagoon.toml")),
    ("orbit", include_str!("../../../dist/themes/orbit.toml")),
    ("poster", include_str!("../../../dist/themes/poster.toml")),
    ("rain", include_str!("../../../dist/themes/rain.toml")),
    (
        "terminal",
        include_str!("../../../dist/themes/terminal.toml"),
    ),
];
const AURORA: &str = include_str!("../../../dist/themes/aurora.toml");

const SHADERS: [(&str, &str); 11] = [
    ("arcade", include_str!("../../../dist/shaders/arcade.frag")),
    ("aurora", include_str!("../../../dist/shaders/aurora.frag")),
    ("crt", include_str!("../../../dist/shaders/crt.frag")),
    ("dunes", include_str!("../../../dist/shaders/dunes.frag")),
    ("glow", include_str!("../../../dist/shaders/glow.frag")),
    ("ink", include_str!("../../../dist/shaders/ink.frag")),
    ("lagoon", include_str!("../../../dist/shaders/lagoon.frag")),
    ("orbit", include_str!("../../../dist/shaders/orbit.frag")),
    ("poster", include_str!("../../../dist/shaders/poster.frag")),
    ("rain", include_str!("../../../dist/shaders/rain.frag")),
    (
        "terminal",
        include_str!("../../../dist/shaders/terminal.frag"),
    ),
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("can't read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {message}", path.display())]
    Parse { path: PathBuf, message: String },
    #[error("{}: there is no theme {name:?}, only {} and files like \"/etc/greetlock/theme.toml\"", path.display(), themes())]
    Theme { path: PathBuf, name: String },
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub general: General,
    pub lock: Lock,
    pub greeter: Greeter,
    pub splash: Splash,
    pub animation: Animations,
    pub background: Vec<Background>,
    pub shape: Vec<Shape>,
    pub image: Vec<Image>,
    pub avatar: Vec<Avatar>,
    pub users: Vec<Users>,
    pub button: Vec<Button>,
    pub label: Vec<Label>,
    pub bar: Vec<Bar>,
    pub input: Vec<Input>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct General {
    /// The look that this config adds to: one that greetlock has, or the path of a file
    pub theme: Option<String>,
    pub font: String,
    pub hide_cursor: bool,
    /// Enter does nothing while nothing was typed
    pub ignore_empty: bool,
    /// Users that are not offered on the login screen or for switching
    pub hidden_users: Vec<String>,
    /// Where the pictures of the users are, the first one that is there counts. `~/` is only for who locked the screen
    pub avatars: Vec<String>,
    /// For the pixels of a picture at most, in MiB. One that needs more isn't shown
    pub picture_memory: NonZeroU32,
    /// The same for the pictures of the users, who choose them by themselves
    pub avatar_memory: NonZeroU32,
    /// How long a failure is shown, in milliseconds
    pub fail_timeout: u64,
    pub display_off: DisplayOff,
    pub renderer: Renderer,
    /// What the config's sizes are measured by
    pub sizes: Sizes,
    /// What `zoom` and `scale` do to backgrounds with a shader that don't say it themselves
    pub scene: Scene,
    /// How much larger everything is than its size says, on every display
    pub zoom: f32,
    /// Pixels for each unit of a size, instead of what fits the display, by the name of the display or a part of it
    pub scale: BTreeMap<String, f32>,
}

/// What is the same on every display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Sizes {
    /// How many millimeters a thing has
    #[default]
    Physical,
    /// How much of the display it takes
    Screen,
}

/// How much of what a shader draws is on the display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scene {
    #[default]
    Whole,
    /// It is as large in comparison with everything else as on a display on which one unit is one, so a part of it can be
    /// outside
    Zoom,
}

impl General {
    /// For the pixels of any picture, in bytes.
    #[must_use]
    pub fn picture_limit(&self) -> usize {
        self.picture_memory.get() as usize * (1 << 20)
    }

    #[must_use]
    pub fn zoom(&self) -> f32 {
        if self.zoom.is_finite() {
            self.zoom.clamp(0.25, 4.0)
        } else {
            1.0
        }
    }

    #[must_use]
    pub fn avatar_limit(&self) -> usize {
        let own = self.avatar_memory.get() as usize * (1 << 20);
        own.min(self.picture_limit())
    }
}

const PICTURE_MEMORY: NonZeroU32 = NonZeroU32::new(512).unwrap();
/// 4096x4096 pixels
const AVATAR_MEMORY: NonZeroU32 = NonZeroU32::new(64).unwrap();

impl Default for General {
    fn default() -> Self {
        Self {
            theme: None,
            font: "sans-serif".into(),
            hide_cursor: true,
            ignore_empty: true,
            hidden_users: Vec::new(),
            avatars: vec![
                "/var/lib/AccountsService/icons/{user}".into(),
                "~/.face".into(),
            ],
            picture_memory: PICTURE_MEMORY,
            avatar_memory: AVATAR_MEMORY,
            fail_timeout: 3000,
            display_off: DisplayOff::default(),
            renderer: Renderer::Auto,
            sizes: Sizes::default(),
            scene: Scene::default(),
            zoom: 1.0,
            scale: BTreeMap::new(),
        }
    }
}

/// After how many seconds with nobody there the displays are turned off. 0: never.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct DisplayOff {
    pub ac: u32,
    pub battery: u32,
}

impl DisplayOff {
    pub const NEVER: Self = Self { ac: 0, battery: 0 };
}

impl Default for DisplayOff {
    fn default() -> Self {
        Self {
            ac: 600,
            battery: 60,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Renderer {
    /// The GPU, or the CPU where that doesn't work
    Auto,
    Gl,
    Cpu,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Lock {
    pub pam_service: String,
    pub start_check: StartCheck,
    pub fingerprint: bool,
    pub switch_user: bool,
    pub fade: Fade,
}

impl Default for Lock {
    fn default() -> Self {
        Self {
            pam_service: "greetlock".into(),
            start_check: StartCheck::Key,
            fingerprint: false,
            switch_user: true,
            fade: Fade::Capture,
        }
    }
}

/// When PAM starts. It gets the password with Enter in any case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StartCheck {
    Enter,
    /// With the first character that is typed
    Key,
    /// As soon as the screen is locked
    Lock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Fade {
    /// From and to a picture of the desktop, taken right before locking
    Capture,
    /// The compositor shows the desktop behind a translucent lock screen. Few do, others show black
    Compositor,
    None,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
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

/// The boot splash.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Splash {
    /// Another look than the one in `[general]`
    pub theme: Option<String>,
    /// Instead of the keyboard layout in `/etc/vconsole.conf`
    pub layout: Option<String>,
    pub variant: Option<String>,
    pub options: Option<String>,
    /// Whether the picture stays until greetlock's login screen says that it is there
    pub handover: bool,
    /// When systemd asks on the console as well
    pub console_prompt: ConsolePrompt,
    /// For how many seconds at most it leaves the firmware's picture alone until the graphics card's driver is there
    pub wait_for_driver: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConsolePrompt {
    /// Once the splash has ended with an error
    #[default]
    OnFailure,
    /// Also behind the splash
    Always,
}

impl Default for Splash {
    fn default() -> Self {
        Self {
            theme: None,
            layout: None,
            variant: None,
            options: None,
            handover: true,
            console_prompt: ConsolePrompt::default(),
            wait_for_driver: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Animations {
    pub fade_in: Animation,
    pub fade_out: Animation,
    /// The fade in of the login screen
    pub greeter_fade_in: Animation,
    pub dots: Animation,
    pub colors: Animation,
    /// From the widgets of one stage to those of another
    pub stages: Animation,
    /// The field after a wrong password
    pub shake: Animation,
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
            stages: Animation {
                ms: 200,
                curve: smooth,
            },
            shake: Animation {
                ms: 450,
                curve: [0.0, 0.0, 1.0, 1.0],
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Lock,
    Greeter,
    Splash,
}

/// What the user is doing. Only for themes with widgets that aren't there all the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Nothing yet
    Idle,
    /// Types the password
    #[default]
    Asking,
    /// Looks at the list of users
    Choosing,
}

/// Where or when a widget is shown: `"idle"` or `["idle", "asking"]`. Always if there is nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Only<T>(Option<Vec<T>>);

impl<T> Default for Only<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: PartialEq> Only<T> {
    #[must_use]
    pub fn includes(&self, one: &T) -> bool {
        self.0.as_ref().is_none_or(|some| some.contains(one))
    }
}

impl<T: Serialize> Serialize for Only<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Only<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OnlyVisitor<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyVisitor<T> {
            type Value = Vec<T>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("one of the names, or a list of some")
            }

            // By these the errors say which names there are
            fn visit_str<E: de::Error>(self, name: &str) -> Result<Vec<T>, E> {
                T::deserialize(name.into_deserializer()).map(|one| vec![one])
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut names: A) -> Result<Vec<T>, A::Error> {
                let mut some = Vec::new();
                while let Some(one) = names.next_element()? {
                    some.push(one);
                }
                Ok(some)
            }
        }
        // Compiled, it is as `serialize` below wrote it
        if !deserializer.is_human_readable() {
            return Option::deserialize(deserializer).map(Self);
        }
        let some = deserializer.deserialize_any(OnlyVisitor(PhantomData))?;
        Ok(Self(Some(some)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Place {
    pub anchor: Anchor,
    pub x: Length,
    pub y: Length,
}

/// The same on every display, see `physical`, or a part of the output, or both: `12`, `"12%"` or `"12% + 40"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    Units(f32),
    Percent(f32),
    /// Percent and units
    Sum(f32, f32),
}

impl Default for Length {
    fn default() -> Self {
        Self::Units(0.0)
    }
}

impl Length {
    /// In physical pixels.
    #[must_use]
    pub fn resolve(self, whole: f32, scale: f32) -> f32 {
        match self {
            Self::Units(units) => units * scale,
            Self::Percent(percent) => whole * percent / 100.0,
            Self::Sum(percent, units) => whole * percent / 100.0 + units * scale,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        let number = |text: &str| {
            let number = text.trim().parse::<f32>().ok();
            number.filter(|number| number.is_finite())
        };
        let (percent, rest) = text.split_once('%')?;
        let percent = number(percent)?;
        let rest = rest.trim();
        if rest.is_empty() {
            return Some(Self::Percent(percent));
        }
        let units = match (rest.strip_prefix('+'), rest.strip_prefix('-')) {
            (Some(units), _) => number(units)?,
            (_, Some(units)) => -number(units)?,
            _ => return None,
        };
        Some(Self::Sum(percent, units))
    }
}

impl<'de> Deserialize<'de> for Length {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LengthVisitor;
        impl Visitor<'_> for LengthVisitor {
            type Value = Length;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a number, a percentage like \"12%\", or both: \"12% + 40\"")
            }

            #[allow(clippy::cast_precision_loss)]
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Length, E> {
                Ok(Length::Units(value as f32))
            }

            #[allow(clippy::cast_possible_truncation)]
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Length, E> {
                Ok(Length::Units(value as f32))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Length, E> {
                Length::parse(value)
                    .ok_or_else(|| E::invalid_value(de::Unexpected::Str(value), &self))
            }
        }
        if !deserializer.is_human_readable() {
            let (percent, units) = <(Option<f32>, Option<f32>)>::deserialize(deserializer)?;
            return Ok(match (percent, units) {
                (Some(percent), Some(units)) => Length::Sum(percent, units),
                (Some(percent), None) => Length::Percent(percent),
                (None, units) => Length::Units(units.unwrap_or_default()),
            });
        }
        deserializer.deserialize_any(LengthVisitor)
    }
}

impl Serialize for Length {
    /// Only for the compiled form: the percentage and the units, as far as there are any
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Units(units) => (None, Some(units)),
            Self::Percent(percent) => (Some(percent), None),
            Self::Sum(percent, units) => (Some(percent), Some(units)),
        }
        .serialize(serializer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Background {
    /// The name of an output, or the start of its description
    pub output: Option<String>,
    pub mode: Only<Mode>,
    /// An image, or "screenshot" for the desktop, on the lock screen
    pub path: Option<String>,
    pub color: Gradient,
    /// Lights on top of the color
    pub glow: Vec<Glow>,
    pub blur: Option<Blur>,
    /// The name of one of greetlock's own, or the path of one in the form of Shadertoy
    pub shader: Option<String>,
    pub animate: Animate,
    /// How often the shader is drawn in a second
    pub fps: f32,
    /// Of the display, from 0 to 1. Less is less work
    pub resolution: f32,
    /// Instead of the one in `[general]`
    pub scene: Option<Scene>,
    /// The shader is on top of what is behind it, and says with the alpha of its color how much of that it hides
    pub overlay: bool,
    pub z: i32,
}

/// When a shader moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Animate {
    /// Not while the machine runs on its battery
    #[default]
    Ac,
    Always,
    Never,
}

impl Background {
    /// The one of the config, or of greetlock itself.
    #[must_use]
    pub fn shader(&self) -> Option<Shader> {
        let name = self.shader.as_ref()?;
        let known = SHADERS.iter().find(|(known, _)| known == name);
        let source = match known {
            Some((_, source)) => Ok((*source).to_owned()),
            None => std::fs::read_to_string(name),
        };
        let source = source.inspect_err(|e| tracing::error!("can't read the shader {name}: {e}"));
        Some(Shader {
            name: name.clone(),
            source: source.ok()?,
            overlay: self.overlay,
        })
    }

    /// If it isn't one of greetlock's own.
    #[must_use]
    pub fn shader_file(&self) -> Option<&str> {
        let name = self.shader.as_deref()?;
        let known = SHADERS.iter().any(|(known, _)| *known == name);
        (!known).then_some(name)
    }

    /// For the still pictures of the shader: something else for another shader, also under the same name. `None` if the config
    /// names a picture.
    #[must_use]
    pub fn still(&self) -> Option<String> {
        if self.path.is_some() {
            return None;
        }
        // FNV-1a, which stays the same with every version of Rust
        let hash = self
            .shader()?
            .source
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        Some(format!("{hash:016x}"))
    }

    /// How many pixels of a display are drawn.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )] // Displays have some thousand
    pub fn part_of(&self, (width, height): (u32, u32)) -> (u32, u32) {
        let part = |x: u32| {
            (x as f32 * self.resolution.clamp(0.05, 1.0))
                .round()
                .max(1.0) as u32
        };
        (part(width), part(height))
    }

    /// Something to show where there is no GPU for the shader. Otherwise that is what is behind it.
    #[must_use]
    pub fn has_still(&self) -> bool {
        let default = Self::default();
        self.shader.is_none()
            || self.path.is_some()
            || !self.glow.is_empty()
            || self.color != default.color
    }
}

impl Default for Background {
    fn default() -> Self {
        Self {
            output: None,
            mode: Only::default(),
            path: None,
            color: Gradient::solid(Color::new(17, 17, 17, 255)),
            glow: Vec::new(),
            blur: None,
            shader: None,
            animate: Animate::default(),
            fps: 30.0,
            resolution: 1.0,
            scene: None,
            overlay: false,
            z: -100,
        }
    }
}

pub const SCREENSHOT: &str = "screenshot";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Shape {
    pub output: Option<String>,
    pub mode: Only<Mode>,
    pub when: Only<Stage>,
    pub at: Place,
    pub width: Length,
    pub height: Length,
    pub color: Color,
    /// Of what is behind it, seen through the color
    pub blur: Option<Blur>,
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
            mode: Only::default(),
            when: Only::default(),
            at: Place::default(),
            width: Length::Units(100.0),
            height: Length::Units(100.0),
            color: Color::new(17, 17, 17, 255),
            blur: None,
            radius: Radius::default(),
            border: 0.0,
            border_color: Gradient::solid(Color::new(255, 255, 255, 255)),
            shadow: None,
            on_click: None,
            z: -50,
        }
    }
}

/// How far the boot is. Only the boot splash has something to show there, and only if it knows.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Bar {
    pub output: Option<String>,
    pub at: Place,
    pub width: Length,
    pub height: Length,
    pub radius: Radius,
    /// The whole way
    pub color: Color,
    /// What is done
    pub done_color: Color,
    pub z: i32,
}

impl Default for Bar {
    fn default() -> Self {
        Self {
            output: None,
            at: Place::default(),
            width: Length::Units(400.0),
            height: Length::Units(6.0),
            radius: Radius::Round,
            color: Color::new(255, 255, 255, 51),
            done_color: Color::new(255, 255, 255, 217),
            z: 0,
        }
    }
}

/// A size like that, or `"round"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Radius {
    Units(f32),
    Round,
}

impl Default for Radius {
    fn default() -> Self {
        Self::Units(0.0)
    }
}

impl Radius {
    #[must_use]
    pub fn resolve(self, width: f32, height: f32, scale: f32) -> f32 {
        let most = width.min(height) / 2.0;
        match self {
            Self::Units(units) => (units * scale).clamp(0.0, most.max(0.0)),
            Self::Round => most,
        }
    }
}

impl Serialize for Radius {
    /// Only for the compiled form
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Units(units) => Some(units),
            Self::Round => None,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Radius {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged, expecting = "a number or \"round\"")]
        enum Repr {
            Units(f32),
            Word(String),
        }
        if !deserializer.is_human_readable() {
            let units = Option::deserialize(deserializer)?;
            return Ok(units.map_or(Self::Round, Self::Units));
        }
        match Repr::deserialize(deserializer)? {
            Repr::Units(units) => Ok(Self::Units(units)),
            Repr::Word(word) if word == "round" => Ok(Self::Round),
            Repr::Word(word) => Err(de::Error::invalid_value(
                de::Unexpected::Str(&word),
                &"a number or \"round\"",
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Image {
    pub output: Option<String>,
    pub mode: Only<Mode>,
    pub when: Only<Stage>,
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
            mode: Only::default(),
            when: Only::default(),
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

/// The picture of the selected user in a circle, or the first letter of the name.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Avatar {
    pub output: Option<String>,
    pub mode: Only<Mode>,
    pub when: Only<Stage>,
    pub at: Place,
    pub size: f32,
    pub border: f32,
    pub border_color: Gradient,
    pub font: Option<String>,
    pub shadow: Option<Shadow>,
    pub on_click: Option<Action>,
    pub z: i32,
}

impl Default for Avatar {
    fn default() -> Self {
        Self {
            output: None,
            mode: Only::default(),
            when: Only::default(),
            at: Place::default(),
            size: 60.0,
            border: 0.0,
            border_color: Gradient::solid(Color::new(255, 255, 255, 255)),
            font: None,
            shadow: None,
            on_click: None,
            z: 0,
        }
    }
}

/// Everybody side by side while somebody is chosen, and otherwise only who is, in the middle.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Users {
    pub output: Option<String>,
    pub mode: Only<Mode>,
    pub when: Only<Stage>,
    pub at: Place,
    /// Of the pictures
    pub size: f32,
    /// From one to the next
    pub step: f32,
    /// How many are shown at once, if there is room for them. The others come when the selection gets there
    pub columns: usize,
    /// Around the selected one
    pub selected_color: Color,
    /// Around the one under the pointer, and behind the arrows to those that aren't shown
    pub hover_color: Color,
    /// Of the mark on who is logged in
    pub mark_color: Color,
    pub font: Option<String>,
    pub font_size: f32,
    pub weight: u16,
    pub color: Color,
    pub shadow: Option<Shadow>,
    pub z: i32,
}

impl Default for Users {
    fn default() -> Self {
        Self {
            output: None,
            mode: Only::default(),
            when: Only::default(),
            at: Place::default(),
            size: 72.0,
            step: 124.0,
            columns: 7,
            selected_color: Color::new(255, 255, 255, 230),
            hover_color: Color::new(255, 255, 255, 90),
            mark_color: Color::new(255, 149, 0, 255),
            font: None,
            font_size: 18.0,
            weight: 600,
            color: Color::new(255, 255, 255, 255),
            shadow: None,
            z: 0,
        }
    }
}

/// An icon in a circle.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Button {
    pub output: Option<String>,
    pub mode: Only<Mode>,
    pub when: Only<Stage>,
    pub at: Place,
    pub size: f32,
    pub icon: Icon,
    /// Of the icon
    pub icon_color: Color,
    pub color: Color,
    /// Under the pointer
    pub hover_color: Color,
    pub on_click: Option<Action>,
    pub z: i32,
}

impl Default for Button {
    fn default() -> Self {
        Self {
            output: None,
            mode: Only::default(),
            when: Only::default(),
            at: Place::default(),
            size: 44.0,
            icon: Icon::PowerOff,
            icon_color: Color::new(255, 255, 255, 255),
            color: Color::new(255, 255, 255, 51),
            hover_color: Color::new(255, 255, 255, 102),
            on_click: None,
            z: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Label {
    pub output: Option<String>,
    pub mode: Only<Mode>,
    pub when: Only<Stage>,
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
            mode: Only::default(),
            when: Only::default(),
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

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Input {
    pub output: Option<String>,
    pub mode: Only<Mode>,
    pub when: Only<Stage>,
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
    /// Shown while nothing was typed
    pub placeholder: String,
    /// Shown instead while there is a question of PAM or greetd, such as for a one-time code, or one of the boot
    pub prompt_text: String,
    pub check_text: String,
    pub fail_text: String,
    /// Shown for a user who gets switched to instead of asked for a password here
    pub switch_text: String,
    /// Written for each typed character instead of a dot, such as `*`
    pub dot: Option<char>,
    /// A block after what was typed, which blinks as in a terminal
    pub cursor: bool,
    /// The diameter of a dot, in parts of the height
    pub dot_size: f32,
    /// The space between dots, in parts of a dot
    pub dot_spacing: f32,
    /// Don't show how many characters were typed: the border changes its color instead
    pub hide_length: bool,
    /// Where the text and the dots are: in the middle, or from the left
    pub align: Align,
    /// A button at the right end, once there is something to submit. While it is checked, something turns there
    pub submit: bool,
    /// An icon while caps lock is on
    pub caps_icon: bool,
    /// How far the field moves to the sides after a wrong password
    pub shake: f32,
    pub shadow: Option<Shadow>,
    pub z: i32,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            output: None,
            mode: Only::default(),
            when: Only::default(),
            at: Place::default(),
            width: Length::Units(400.0),
            height: Length::Units(60.0),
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
            prompt_text: "{prompt}".into(),
            check_text: String::new(),
            fail_text: "{error}".into(),
            switch_text: "Enter to switch to {name}".into(),
            dot: None,
            cursor: false,
            dot_size: 0.22,
            dot_spacing: 0.35,
            hide_length: false,
            align: Align::Center,
            submit: false,
            caps_icon: false,
            shake: 0.0,
            shadow: None,
            z: 0,
        }
    }
}

/// What a click or tap on a widget does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    NextUser,
    PreviousUser,
    NextSession,
    PreviousSession,
    /// Opens the list of users
    ChooseUser,
    /// Opens the field
    Ask,
    /// What Enter does
    Submit,
    Suspend,
    Reboot,
    PowerOff,
    // Last: serde numbers what it writes with those that are skipped, and what it reads without them
    /// One of the list, by their number
    #[serde(skip)]
    User(usize),
    /// Only selects them, so that others get into view
    #[serde(skip)]
    Look(usize),
}

impl Config {
    pub fn parse(text: &str, path: &Path) -> Result<Self, Error> {
        Self::parse_for(text, path, false)
    }

    /// What the boot splash shows, which can have a theme of its own.
    pub fn parse_for_splash(text: &str, path: &Path) -> Result<Self, Error> {
        Self::parse_for(text, path, true)
    }

    fn parse_for(text: &str, path: &Path, splash: bool) -> Result<Self, Error> {
        // By itself first: only then errors can say the line
        let own: Self = read(text, path)?;
        let of_splash = own.splash.theme.as_ref().filter(|_| splash);
        let Some(name) = of_splash.or(own.general.theme.as_ref()).cloned() else {
            return Ok(own);
        };
        let (theme, theme_path) = theme(&name, path)?;
        read::<Self>(&theme, &theme_path)?;
        let mut all = read(&theme, &theme_path)?;
        let mut own_table = read(text, path)?;
        if of_splash.is_some() {
            only_for_splash(&mut own_table);
        }
        change_backgrounds(&mut all, &mut own_table);
        merge(&mut all, own_table);
        all.try_into().map_err(|e: toml::de::Error| Error::Parse {
            path: path.into(),
            message: e.to_string(),
        })
    }

    pub fn load(path: &Path) -> Result<Self, Error> {
        Self::parse(&read_file(path)?, path)
    }

    /// See `parse_for_splash`.
    pub fn load_for_splash(path: &Path) -> Result<Self, Error> {
        Self::parse_for_splash(&read_file(path)?, path)
    }

    /// The one it comes with.
    #[must_use]
    pub fn built_in() -> Self {
        Self::parse(BUILT_IN, Path::new("built-in")).unwrap_or_default()
    }

    /// Never fails: with a broken file it locks with the look it comes with.
    #[must_use]
    pub fn load_or_built_in(path: &Path) -> Self {
        Self::load(path).unwrap_or_else(|error| {
            tracing::error!("{error}");
            tracing::warn!("using the built-in config");
            Self::built_in()
        })
    }

    /// Parsed, with the theme merged into it: what the boot splash reads, which then needs no parser. Only the programs
    /// of the same build can read it.
    pub fn compile(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_stdvec(self)
    }

    /// From `compile`.
    pub fn from_compiled(bytes: &[u8]) -> Result<Self, postcard::Error> {
        match postcard::take_from_bytes(bytes)? {
            (config, []) => Ok(config),
            _ => Err(postcard::Error::DeserializeBadEncoding),
        }
    }

    /// If it isn't one of greetlock's own.
    #[must_use]
    pub fn theme_file(&self) -> Option<&Path> {
        let theme = Path::new(self.general.theme.as_ref()?);
        theme.is_absolute().then_some(theme)
    }

    /// Images that aren't there.
    #[must_use]
    pub fn missing_files(&self) -> Vec<&str> {
        let backgrounds = self.background.iter().filter_map(|b| b.path.as_deref());
        let images = self.image.iter().map(|i| i.path.as_str());
        let shaders = self.background.iter().filter_map(Background::shader_file);
        backgrounds
            .filter(|path| *path != SCREENSHOT)
            .chain(images)
            .chain(shaders)
            // One per user, and not everybody has to have one
            .filter(|path| !path.contains("{user}") && !path.starts_with("~/"))
            .filter(|path| !Path::new(path).exists())
            .collect()
    }
}

fn read_file(path: &Path) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.into(),
        source,
    })
}

fn read<T: serde::de::DeserializeOwned>(text: &str, path: &Path) -> Result<T, Error> {
    toml::from_str(text).map_err(|e| Error::Parse {
        path: path.into(),
        message: e.to_string(),
    })
}

fn themes() -> String {
    let names = THEMES.iter().map(|(name, _)| format!("{name:?}"));
    names.collect::<Vec<_>>().join(", ")
}

/// Its text and where that is from.
fn theme(name: &str, config: &Path) -> Result<(String, PathBuf), Error> {
    if let Some((_, text)) = THEMES.iter().find(|(known, _)| *known == name) {
        return Ok(((*text).into(), format!("the theme {name:?}").into()));
    }
    // From where it was started doesn't matter, nor whose home it is
    let path = Path::new(name);
    if !path.is_absolute() {
        return Err(Error::Theme {
            path: config.into(),
            name: name.into(),
        });
    }
    Ok((read_file(path)?, path.into()))
}

/// Takes away the widgets that belong to the other look: all that don't say on which screen they are. A bar can't say it,
/// and is only on the splash anyway.
fn only_for_splash(config: &mut toml::Table) {
    config.retain(|name, value| match value {
        toml::Value::Array(widgets) if name != "bar" => {
            widgets.retain(|widget| widget.get("mode").is_some());
            // An empty list would take the place of the theme's
            !widgets.is_empty()
        }
        _ => true,
    });
}

/// A background of the config that names nothing to show is the one of the theme, with what the config says about it. It takes
/// its place, or is on top of it if it is only for some displays or screens.
fn change_backgrounds(theme: &mut toml::Table, config: &mut toml::Table) {
    let tables = |all: &mut toml::Table| match all.remove("background") {
        Some(toml::Value::Array(backgrounds)) => backgrounds,
        _ => Vec::new(),
    };
    let is_overlay =
        |b: &toml::Value| b.get("overlay").and_then(toml::Value::as_bool) == Some(true);
    let shows = |b: &toml::Table| {
        ["shader", "path", "color", "glow"]
            .iter()
            .any(|key| b.contains_key(*key))
    };
    let (mut of_theme, own) = (tables(theme), tables(config));
    let main = of_theme.iter().position(|b| !is_overlay(b));
    let mut more = Vec::new();
    for background in own {
        let (Some(main), toml::Value::Table(own)) = (main, &background) else {
            more.push(background);
            continue;
        };
        let changed = of_theme.get_mut(main).filter(|_| !shows(own));
        let Some(toml::Value::Table(changed)) = changed else {
            more.push(background);
            continue;
        };
        if own.contains_key("output") || own.contains_key("mode") {
            let mut other = changed.clone();
            other.extend(own.clone());
            more.push(toml::Value::Table(other));
        } else {
            changed.extend(own.clone());
        }
    }
    of_theme.extend(more);
    if !of_theme.is_empty() {
        theme.insert("background".into(), toml::Value::Array(of_theme));
    }
}

/// Widgets come on top of those of the theme, everything else replaces what it has.
fn merge(theme: &mut toml::Table, config: toml::Table) {
    for (key, value) in config {
        match (theme.get_mut(&key), value) {
            (Some(toml::Value::Table(theme)), toml::Value::Table(own)) => merge(theme, own),
            (Some(toml::Value::Array(theme)), toml::Value::Array(own))
                if own.first().is_some_and(toml::Value::is_table) =>
            {
                theme.extend(own);
            }
            (_, value) => {
                theme.insert(key, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, String> {
        Config::parse(text, Path::new("test.toml")).map_err(|e| e.to_string())
    }

    #[test]
    fn nothing_gets_lost_by_compiling() {
        let every = r##"
            [general]
            theme = "dusk"
            zoom = 1.2
            scale = { "eDP-1" = 2.0 }
            [[background]]
            mode = "splash"
            glow = [{ color = "#ff000080", x = 1, y = 2, size = 3 }]
            blur = { size = 5 }
            color = { colors = ["#000000", "#ffffff"], angle = 45 }
            [[shape]]
            mode = ["lock", "greeter"]
            width = "12% + 40"
            height = "3%"
            blur = { passes = 2 }
            radius = 4
            on_click = "power-off"
            [[button]]
            on_click = "reboot"
            [[button]]
            on_click = "suspend"
            [[button]]
            on_click = "submit"
            [[bar]]
            radius = "round"
        "##;
        let default = BUILT_IN.to_owned();
        for text in [every, default.as_str()] {
            let config = Config::parse(text, Path::new("test")).unwrap();
            let read = Config::from_compiled(&config.compile().unwrap()).unwrap();
            assert_eq!(format!("{read:?}"), format!("{config:?}"));
        }
    }

    #[test]
    fn built_in_config_is_valid_and_can_be_typed_into() {
        let config = parse(BUILT_IN).unwrap();
        assert!(!config.background.is_empty());
        for mode in [Mode::Lock, Mode::Greeter, Mode::Splash] {
            assert!(
                config
                    .input
                    .iter()
                    .any(|i| i.output.is_none() && i.mode.includes(&mode)),
                "a password field in {mode:?}"
            );
        }
    }

    #[test]
    fn the_time_until_the_displays_are_off() {
        let of = |text: &str| parse(text).map(|config| config.general.display_off);
        let default = DisplayOff {
            ac: 600,
            battery: 60,
        };
        assert_eq!(of(""), Ok(default));
        assert_eq!(of(BUILT_IN), Ok(default));
        assert_eq!(
            of("[general]\ndisplay_off = { ac = 0 }"),
            Ok(DisplayOff { ac: 0, ..default })
        );
        for wrong in ["{ ac = -1 }", "{ mains = 5 }", "60"] {
            assert!(of(&format!("[general]\ndisplay_off = {wrong}")).is_err());
        }
    }

    #[test]
    fn all_themes_can_be_typed_into() {
        for (name, text) in THEMES {
            let config = parse(text).unwrap();
            for mode in [Mode::Lock, Mode::Greeter, Mode::Splash] {
                let mut fields = config.input.iter();
                assert!(
                    fields.any(|i| i.output.is_none()
                        && i.mode.includes(&mode)
                        && i.when.includes(&Stage::Asking)),
                    "a password field of {name} in {mode:?}"
                );
            }
            for background in &config.background {
                assert!(
                    background.has_still() || background.overlay,
                    "nothing to show in {name} without a GPU"
                );
                assert_eq!(background.shader_file(), None, "a shader of {name}");
            }
        }
    }

    #[test]
    fn aurora_is_dusk_with_another_background() {
        let [mut aurora, mut dusk] =
            ["aurora", "dusk"].map(|name| parse(&format!("[general]\ntheme = {name:?}")).unwrap());
        // Something else to show without a GPU
        assert!(aurora.background.iter().all(Background::has_still));
        for config in [&mut aurora, &mut dusk] {
            config.background.clear();
            config.general.theme = None;
        }
        assert_eq!(format!("{aurora:?}"), format!("{dusk:?}"));
    }

    #[test]
    fn a_config_adds_to_its_theme() {
        let theme = parse("[general]\ntheme = \"dusk\"").unwrap();
        let config = "[general]\ntheme = \"dusk\"\nfont = \"Mono\"\n[animation]\ndots = { ms = 1 }\n\
                      [[background]]\npath = \"/a\"\n[[label]]\ntext = \"x\"";
        let config = parse(config).unwrap();
        assert_eq!(config.general.font, "Mono");
        assert_eq!(config.general.hide_cursor, theme.general.hide_cursor);
        assert_eq!(config.animation.dots.ms, 1);
        assert_eq!(config.animation.fade_in, theme.animation.fade_in);
        assert_eq!(config.background.len(), theme.background.len() + 1);
        let last = config.background.last().unwrap();
        assert_eq!(last.path.as_deref(), Some("/a"));
        assert_eq!(config.label.len(), theme.label.len() + 1);
        assert_eq!(config.input.len(), theme.input.len());

        for unknown in ["dawn", "theme.toml", "../dusk"] {
            let error = parse(&format!("[general]\ntheme = {unknown:?}")).unwrap_err();
            assert!(error.contains("no theme"), "{error}");
        }
        let error = parse("[general]\ntheme = \"/nonexistent.toml\"").unwrap_err();
        assert!(error.contains("/nonexistent.toml"), "{error}");
        let error = parse("[general]\ntheme = \"dusk\"\n[[label]]\ncolour = 1").unwrap_err();
        assert!(error.contains("line 4"), "{error}");
    }

    #[test]
    fn the_splash_can_have_a_theme_of_its_own() {
        let path = Path::new("test.toml");
        let look = |c: &Config| format!("{:?}{:?}{:?}{:?}", c.label, c.input, c.bar, c.background);
        // Neither of them has anything of the other one, also not what the config adds to it
        let text = "[general]\ntheme = \"terminal\"\n[splash]\ntheme = \"dusk\"\n\
            [[background]]\nshader = \"rain\"\n[[label]]\ntext = \"mine\"";
        let dusk = parse("[general]\ntheme = \"dusk\"").unwrap();
        let splash = Config::parse_for_splash(text, path).unwrap();
        assert_eq!(look(&splash), look(&dusk));
        let others = Config::parse(text, path).unwrap();
        let without = text.replace("[splash]\ntheme = \"dusk\"", "");
        assert_eq!(look(&others), look(&parse(&without).unwrap()));
        // Unless it is for the splash
        let more = format!("{text}\n[[label]]\nmode = \"splash\"\ntext = \"boot\"");
        let splash = Config::parse_for_splash(&more, path).unwrap();
        assert_eq!(splash.label.len(), dusk.label.len() + 1);

        // Without one it is the same for all
        let splash = Config::parse_for_splash(&without, path).unwrap();
        assert_eq!(look(&splash), look(&others));
        // Also where there is none for the others
        let text = "[splash]\ntheme = \"rain\"";
        assert!(parse(text).unwrap().label.is_empty());
        assert!(
            !Config::parse_for_splash(text, path)
                .unwrap()
                .label
                .is_empty()
        );
        let text = "[splash]\ntheme = \"none\"";
        assert!(Config::parse_for_splash(text, path).is_err());
    }

    #[test]
    fn a_config_changes_the_background_of_its_theme() {
        let with = |own: &str| {
            let text = format!("[general]\ntheme = \"terminal\"\n{own}");
            parse(&text).unwrap().background
        };
        let theme = with("");
        let shaders = |all: &[Background]| all.iter().map(|b| b.shader.clone()).collect::<Vec<_>>();

        let still = with("[[background]]\nanimate = \"never\"\nfps = 90");
        assert_eq!(shaders(&still), shaders(&theme));
        assert_eq!(still[0].shader.as_deref(), Some("terminal"));
        assert_eq!(still[0].animate, Animate::Never);
        assert!((still[0].fps - 90.0).abs() < f32::EPSILON);
        assert_eq!(still[0].glow.len(), theme[0].glow.len());

        // Only there: the others keep theirs
        let one = with("[[background]]\noutput = \"eDP-1\"\nanimate = \"never\"");
        assert_eq!(one.len(), theme.len() + 1);
        assert_eq!(
            (one[0].animate, one[0].output.as_deref()),
            (Animate::Ac, None)
        );
        let last = one.last().unwrap();
        assert_eq!(last.shader.as_deref(), Some("terminal"));
        assert_eq!(
            (last.animate, last.output.as_deref()),
            (Animate::Never, Some("eDP-1"))
        );

        for other in [
            "shader = \"glow\"",
            "path = \"/a\"",
            "color = \"#102030\"",
            "glow = []",
        ] {
            let all = with(&format!("[[background]]\n{other}\nanimate = \"never\""));
            assert_eq!(all.len(), theme.len() + 1, "{other}");
            assert_eq!(all[0].animate, Animate::Ac, "{other}");
        }
        assert_eq!(
            parse("[[background]]\nfps = 9").unwrap().background[0].shader,
            None
        );
    }

    #[test]
    fn pictures_have_a_limit() {
        let limits = |text: &str| {
            let general = parse(text).unwrap().general;
            (general.picture_limit() >> 20, general.avatar_limit() >> 20)
        };
        assert_eq!(limits(""), (512, 64));
        let own = "[general]\npicture_memory = 2000\navatar_memory = 100";
        assert_eq!(limits(own), (2000, 100));
        // The first one is for all of them
        assert_eq!(limits("[general]\npicture_memory = 10"), (10, 10));
        for value in ["0", "-1", "\"1G\"", "5000000000"] {
            let error = parse(&format!("[general]\npicture_memory = {value}")).unwrap_err();
            assert!(error.contains("line 2"), "{error}");
        }
    }

    #[test]
    fn stages() {
        let when =
            |text: &str| parse(&format!("[[label]]\n{text}")).map(|c| c.label[0].when.clone());
        let always = when("").unwrap();
        assert!(always.includes(&Stage::Idle) && always.includes(&Stage::Choosing));
        let one = when("when = \"idle\"").unwrap();
        assert!(one.includes(&Stage::Idle) && !one.includes(&Stage::Asking));
        let two = when("when = [\"idle\", \"choosing\"]").unwrap();
        assert!(two.includes(&Stage::Choosing) && !two.includes(&Stage::Asking));
        let error = when("when = \"never\"").unwrap_err();
        assert!(error.contains("choosing"), "{error}");
        assert!(when("when = 1").is_err());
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
        for (text, length) in [
            ("5% + 20", Length::Sum(5.0, 20.0)),
            ("5%-2.5", Length::Sum(5.0, -2.5)),
        ] {
            let config = parse(&format!("[[shape]]\nwidth = \"{text}\"")).unwrap();
            assert_eq!(config.shape[0].width, length);
        }
        assert!((Length::Sum(5.0, 20.0).resolve(1000.0, 2.0) - 90.0).abs() < f32::EPSILON);
        for wrong in ["50", "50% 20", "50% +", "20 + 50%", "50% + 1%"] {
            let error = parse(&format!("[[shape]]\nwidth = \"{wrong}\""));
            assert!(error.is_err(), "{wrong}");
        }
        assert!(parse("[[shape]]\nwidth = \"NaN%\"").is_err());
    }

    #[test]
    fn missing_file_falls_back() {
        let config = Config::load_or_built_in(Path::new("/nonexistent/greetlock.toml"));
        assert!(!config.input.is_empty());
    }
}
