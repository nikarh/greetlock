//! How long pictures of the splash and of the login screen without a compositor take, on the CPU: `mise run bench`.
//!
//! The scenes and the painting are those of the program. The display isn't: the pictures go into ordinary memory, two in
//! turn, as each display has them. What is left out is the way to the display: mapping its memory, which can be slower to
//! write to, and changing to the other picture.

// Sizes of displays and numbers of frames
#![allow(clippy::cast_precision_loss)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_bench::{FRAME, Report, Sample, is_trial};
use greetlock_os::LocalTime;
use greetlock_os::mailbox::{Inbox, Mailbox};
use greetlock_render::cpu::{Painter, Target};
use greetlock_render::style::Color;
use greetlock_render::text::Fonts;
use greetlock_render::{Op, Rect};
use greetlock_scene::config::{Config, Mode, Stage};
use greetlock_scene::images::{Decoded, Images};
use greetlock_scene::scene::{
    Field, Motion, OutputName, Person, Scene, Size, State, Status, Tools,
};
use greetlock_scene::template::Variables;

use crate::app::log;
use crate::journal::Journal;

const SIZE: Size = Size {
    width: 2560,
    height: 1600,
    scale: 1.48,
};

fn pause() -> Duration {
    Duration::from_millis(if is_trial() { 1 } else { 200 })
}

type Font = Option<(PathBuf, u32)>;

/// The splash has a list of its fonts, it doesn't ask fontconfig. Like there, no font is looked for by its characters.
fn find(family: &str, weight: u16, characters: &[char]) -> Font {
    thread_local! {
        static KNOWN: RefCell<HashMap<(String, u16), Font>> = RefCell::default();
    }
    if !characters.is_empty() {
        return None;
    }
    let new = || greetlock_fontconfig::find(family, weight, &[]);
    KNOWN.with_borrow_mut(|known| {
        let font = known.entry((family.to_owned(), weight));
        font.or_insert_with(new).clone()
    })
}

fn rounds(count: usize) -> usize {
    if is_trial() { 2 } else { count }
}

struct Page {
    memory: Vec<u8>,
    ops: Option<Vec<Op>>,
}

struct Bench {
    scene: Scene,
    state: State,
    fonts: Fonts,
    images: Images,
    pictures: Inbox<Decoded>,
    lines: log::Lines,
    painter: Painter,
    pages: [Page; 2],
    log: Option<Journal>,
    /// The login screen as it appears
    opacity: f32,
}

impl Bench {
    fn new(config: &str, mode: Mode) -> Self {
        let config = Rc::new(Config::parse(config, Path::new("bench")).unwrap());
        let page = || Page {
            memory: vec![0; SIZE.width as usize * SIZE.height as usize * 4],
            ops: None,
        };
        let people = [
            ("alice", "Alice Adams"),
            ("bob", "Bob Brown"),
            ("carol", "Carol Clark"),
        ];
        let person = |(user, name): (&str, &str)| Person {
            user: user.into(),
            name: name.into(),
            pictures: config.general.avatars.clone(),
            present: false,
        };
        let asks = mode == Mode::Greeter;
        let (mailbox, pictures) = Mailbox::new().unwrap();
        let mut bench = Self {
            scene: Scene::new(&config, mode, &OutputName::default()),
            state: State {
                variables: Variables::default(),
                commands: vec![String::new(); config.label.len()],
                field: Field {
                    hidden: !asks,
                    ..Field::default()
                },
                stage: if asks { Stage::Asking } else { Stage::Idle },
                people: people.map(person).into(),
                selected: 0,
                progress: None,
                time: LocalTime::now(),
                motion: Motion::default(),
            },
            fonts: Fonts::new(find),
            images: Images::new(&config.general, move |decoded| mailbox.send(decoded)),
            pictures,
            lines: log::Lines::default(),
            painter: Painter::default(),
            pages: [page(), page()],
            log: None,
            opacity: 1.0,
        };
        for path in config.background.iter().filter_map(|b| b.path.as_deref()) {
            bench.images.get(path);
        }
        for person in &bench.state.people {
            bench.images.portrait(&person.pictures, 1);
        }
        while bench.images.are_loading() {
            std::thread::sleep(Duration::from_millis(1));
            while let Some(decoded) = bench.pictures.next() {
                bench.images.loaded(decoded);
            }
        }
        bench
    }

    fn frame(&mut self) -> Sample {
        let now = Instant::now();
        let mut tools = Tools {
            fonts: &mut self.fonts,
            images: &mut self.images,
            desktop: None,
            shaders: false,
            now,
        };
        let mut ops = match &self.log {
            Some(log) => log::draw(log, &self.state, SIZE, tools.fonts, &mut self.lines),
            None => self.scene.draw(&self.state, SIZE, &mut tools),
        };
        if self.opacity < 1.0 {
            let all = Rect::new(0.0, 0.0, SIZE.width as f32, SIZE.height as f32);
            ops.push(Op::fill(
                all,
                Color::new(0, 0, 0, 255).fade(1.0 - self.opacity),
            ));
        }
        let [_, next] = &mut self.pages;
        let mut target = Target {
            data: &mut next.memory,
            width: SIZE.width as usize,
            height: SIZE.height as usize,
            pitch: SIZE.width as usize * 4,
        };
        let before = next.ops.take();
        greetlock_display::paint(&mut self.painter, &mut target, before.as_deref(), &ops);
        next.ops = Some(ops);
        self.pages.swap(0, 1);
        now.elapsed().into()
    }

    fn paced(
        &mut self,
        count: usize,
        pace: Duration,
        mut prepare: impl FnMut(&mut Self, usize),
    ) -> Vec<Sample> {
        let mut next = Instant::now() + pace;
        let mut samples = Vec::new();
        for round in 0..rounds(count) {
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            next = Instant::now() + pace;
            prepare(self, round);
            samples.push(self.frame());
        }
        samples
    }

    /// Somebody asks for a password.
    fn ask(&mut self) {
        self.state.field.hidden = false;
        self.state.stage = Stage::Asking;
        self.state.variables.prompt = "Please enter passphrase for disk root (cryptroot)".into();
    }

    fn rest(&mut self) {
        while {
            self.frame();
            self.scene.is_animating()
        } {}
        self.frame();
    }
}

fn typing(report: &mut Report, name: &str, bench: &mut Bench) {
    bench.rest();
    let key = |bench: &mut Bench, round: usize| {
        bench.state.field.typed = (round + 1) % 9;
        bench.state.field.strokes += 1;
    };
    report.frame(&format!("{name}: a key after a pause"), || {
        bench.paced(8, pause(), key)
    });
    report.frame(&format!("{name}: dots move"), || {
        bench.paced(90, FRAME, |bench, round| {
            if round % 9 == 0 {
                key(bench, round / 9);
            }
        })
    });
    report.frame(&format!("{name}: shake"), || {
        bench.paced(80, FRAME, |bench, round| {
            if round % 40 == 0 {
                bench.state.field.failures += 1;
                bench.state.field.status = Status::Failed;
                bench.state.variables.error = "Wrong, try again".into();
            }
        })
    });
}

/// "plain" has little in it, and is only there for the tests.
fn file(theme: &str) -> &str {
    match theme {
        "plain" => concat!(env!("CARGO_MANIFEST_DIR"), "/../../e2e/plain.toml"),
        name => name,
    }
}

fn splash(report: &mut Report, theme: &str, more: &str) {
    let name = format!("splash {theme}");
    if !report.wants_any(&name) {
        return;
    }
    let config = format!("[general]\ntheme = {:?}\n{more}", file(theme));
    report.frame(&format!("{name}: the first picture"), || {
        let mut bench = Bench::new(&config, Mode::Splash);
        bench.frame();
        (0..rounds(5))
            .map(|_| {
                bench = Bench::new(&config, Mode::Splash);
                bench.frame()
            })
            .collect()
    });
    let mut bench = Bench::new(&config, Mode::Splash);
    bench.rest();
    report.frame(&format!("{name}: the bar moves"), || {
        bench.paced(60, FRAME, |bench, round| {
            bench.state.progress = Some(round as f32 / 60.0);
            bench.state.variables.left = format!("{} s", 9 - round / 7);
            if round % 30 == 0 {
                bench.state.variables.step = format!("Mounting /home/{round}");
            }
        })
    });
    bench.state.progress = None;
    report.frame(&format!("{name}: the question comes and goes"), || {
        bench.paced(6, pause(), |bench, round| {
            if round % 2 == 0 {
                bench.ask();
            } else {
                bench.state.field.hidden = true;
                bench.state.stage = Stage::Idle;
            }
        })
    });
    bench.ask();
    typing(report, &name, &mut bench);
}

fn login(report: &mut Report, theme: &str, more: &str) {
    let name = format!("login {theme}");
    if !report.wants_any(&name) {
        return;
    }
    let config = format!("[general]\ntheme = {:?}\n{more}", file(theme));
    let mut bench = Bench::new(&config, Mode::Greeter);
    bench.rest();
    report.frame(&format!("{name}: fade in"), || {
        let samples = bench.paced(108, FRAME, |bench, round| {
            bench.opacity = (round % 54) as f32 / 54.0;
        });
        bench.opacity = 1.0;
        samples
    });
    if theme != "plain" {
        report.frame(&format!("{name}: everybody appears"), || {
            bench.paced(120, FRAME, |bench, round| {
                bench.state.stage = match round / 30 % 2 {
                    0 => Stage::Choosing,
                    _ => Stage::Asking,
                };
            })
        });
        bench.state.stage = Stage::Asking;
    }
    typing(report, &name, &mut bench);
}

#[test]
#[ignore = "mise run bench"]
fn bench() {
    greetlock_bench::check_environment();
    let wallpaper = greetlock_bench::picture("wallpaper", 3840, 2400);
    let portrait = greetlock_bench::picture("portrait", 1024, 1024);
    let mut report =
        Report::new("The boot splash and the login screen, drawn by the CPU: 2560x1600");
    // Fontconfig has to read its own files the first time
    for family in ["sans-serif", "monospace"] {
        assert!(find(family, 400, &[]).is_some());
    }
    let picture = format!("[[background]]\npath = {wallpaper:?}\n");
    let avatars = format!("avatars = [{portrait:?}]\n");
    splash(&mut report, "plain", &picture);
    splash(&mut report, "aurora", "");
    splash(&mut report, "dusk", "");
    if report.wants_any("splash: the log") {
        let mut bench = Bench::new("", Mode::Splash);
        let line = |i: usize| {
            format!(
                "[{i:5}.123456] systemd[1]: Started unit number {i} of this boot, which has a long name."
            )
        };
        let mut journal = Journal::of_lines((0..200).map(line));
        report.frame("splash: the log appears", || {
            (0..rounds(6))
                .map(|_| {
                    std::thread::sleep(pause());
                    bench.log = None;
                    bench.lines = log::Lines::default();
                    bench.frame();
                    bench.frame();
                    bench.log = Some(std::mem::replace(
                        &mut journal,
                        Journal::of_lines((0..200).map(line)),
                    ));
                    bench.frame()
                })
                .collect()
        });
        report.frame("splash: the log goes on", || {
            bench.paced(30, FRAME, |bench, round| {
                bench.log = Some(Journal::of_lines((round..200 + round).map(line)));
            })
        });
    }
    login(&mut report, "plain", &picture);
    login(&mut report, "aurora", &avatars);
    login(&mut report, "dusk", &avatars);
    report.end();
}
