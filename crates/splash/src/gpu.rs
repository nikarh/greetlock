//! Backgrounds that move while the machine shuts down. The GPU draws the pictures where the displays scan them out, so
//! nothing is copied. It is loaded then, and never for the boot: its libraries aren't in the initramfs.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use greetlock_display::{Cards, Picture};
use greetlock_gl::{Frame, Gl, Scanout};
use greetlock_os::power;
use greetlock_render::{Error, Op};
use greetlock_scene::config::{Animate, Config, Mode};

pub struct Gpu {
    /// By the name of the card
    cards: Vec<(String, Gl)>,
    /// By the name of the output
    screens: HashMap<String, Screen>,
    /// From one picture to the next
    pub every: Duration,
    /// When the backgrounds were moved last
    moved: Option<Instant>,
}

struct Screen {
    card: usize,
    scanout: Scanout,
    /// On the display, or on its way there
    shown: Option<Frame>,
    /// The one before, which the display is done with once the one after it is there
    before: Option<Frame>,
}

/// From one picture to the next, if a background of the config moves now.
fn pace(config: &Config) -> Option<Duration> {
    let backgrounds = config.background.iter();
    let fps = backgrounds
        .filter(|b| b.mode.includes(&Mode::Splash) && b.shader.is_some())
        .filter(|b| match b.animate {
            Animate::Never => false,
            Animate::Ac => !power::on_battery(),
            Animate::Always => true,
        })
        .map(|b| b.fps)
        .reduce(f32::max)?;
    Some(Duration::from_secs_f32(1.0 / fps.clamp(1.0, 240.0)))
}

impl Gpu {
    /// Nothing moves, or there is no GPU that draws: then the still picture stays.
    pub fn new<T>(config: &Config, cards: &Cards<T>) -> Option<Self> {
        let mut gpu = Self {
            cards: Vec::new(),
            screens: HashMap::new(),
            every: pace(config)?,
            moved: None,
        };
        for card in &cards.cards {
            let gl = match Gl::on_card(card.fd()) {
                Ok(gl) => gl,
                Err(error) => {
                    tracing::warn!("{} can't draw: {error}", card.name());
                    continue;
                }
            };
            let index = gpu.cards.len();
            for screen in card.screens.iter().filter(|screen| !screen.is_turned()) {
                match gl.scanout((screen.size.width, screen.size.height)) {
                    Ok(scanout) => {
                        let screen_of = Screen {
                            card: index,
                            scanout,
                            shown: None,
                            before: None,
                        };
                        gpu.screens.insert(screen.name.name.clone(), screen_of);
                    }
                    Err(error) => tracing::warn!("{} stays still: {error}", screen.name.name),
                }
            }
            gpu.cards.push((card.name().to_owned(), gl));
        }
        (!gpu.screens.is_empty()).then_some(gpu)
    }

    pub fn draws(&self, output: &str) -> bool {
        self.screens.contains_key(output)
    }

    /// By how much the backgrounds have to move on since the last time.
    pub fn passed(&mut self, now: Instant) -> Duration {
        let before = self.moved.replace(now).unwrap_or(now);
        now.saturating_duration_since(before)
    }

    /// The next picture of an output. Only once the one before is on the display.
    pub fn draw(&mut self, output: &str, ops: &[Op]) -> Result<Picture, Error> {
        let missing = || Error("nothing draws there".into());
        let screen = self.screens.get_mut(output).ok_or_else(missing)?;
        let (_, gl) = self.cards.get_mut(screen.card).ok_or_else(missing)?;
        if let Some(frame) = screen.before.take() {
            screen.scanout.release(frame);
        }
        let frame = gl.render(&screen.scanout, ops)?;
        let picture = Picture {
            handles: frame.handles,
            pitches: frame.pitches,
            offsets: frame.offsets,
            modifier: frame.modifier,
        };
        screen.before = screen.shown.replace(frame);
        Ok(picture)
    }

    /// Its picture stays as it is from now on.
    pub fn give_up(&mut self, output: &str) {
        self.screens.remove(output);
    }
}
