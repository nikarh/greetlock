//! How long frames of the lock screen take, on the GPU of this machine: `mise run bench`.
//!
//! What runs is what runs on a locked screen too: keys come over the connection, and the pictures go back over it. Only
//! the other end isn't a compositor, but `greetlock_bench::Stub`. Nothing here locks a screen. All but `locking` don't even
//! ask for that: the lock screen is put into the state that it has afterwards.
//!
//! The time of a frame is from when the loop has something to do until the GPU is done, for both displays together: they are
//! drawn one after the other, on one thread.

use std::path::Path;
use std::time::{Duration, Instant};

use greetlock_bench::{
    CAPS_LOCK, Copies, FRAME, Flips, Limit, Locks, Output, Report, Sample, Stub, is_trial,
};
use greetlock_keys::Layout;
use greetlock_os::LocalTime;
use greetlock_render::Error as DrawError;
use greetlock_render::style::{Align, Color};
use greetlock_render::text::{Fonts, Style};
use greetlock_scene::config::{Config, Mode, Stage};
use greetlock_scene::images::Images;
use greetlock_scene::scene::Status;
use wayland_client::Connection;

use super::{App, Auth, Mailbox, Message, Options, People, Phase, Ui};
use crate::auth::Event;
use crate::auth::greetd::{Greetd, Outcome};
use crate::users::{self, User};

/// A laptop with a second display.
const DISPLAYS: [Output; 2] = [
    Output {
        name: "eDP-1",
        size: (2560, 1600),
        millimeters: (345, 215),
        scale: 1.6,
    },
    Output {
        name: "DP-1",
        size: (2560, 1440),
        millimeters: (597, 336),
        scale: 1.0,
    },
];

/// A look with little in it.
const PLAIN: &str = concat!(
    "[general]\ntheme = \"",
    env!("CARGO_MANIFEST_DIR"),
    "/e2e/plain.toml\"\n"
);

/// For the GPU to go to sleep, or at least to slow down.
fn pause() -> Duration {
    Duration::from_millis(if is_trial() { 1 } else { 200 })
}

/// The kernel's numbers of keys.
const A: u32 = 30;
const ESCAPE: u32 = 1;

/// For what has no limit: without a GPU, not optimised and on a busy machine it may take long.
const PATIENCE: Duration = Duration::from_secs(60);

fn rounds(count: usize) -> usize {
    if is_trial() { 2 } else { count }
}

struct Bench {
    ui: Ui,
    stub: Stub,
}

impl Bench {
    /// Ready to lock, as in standby.
    fn new(config: &str, locks: Locks) -> Self {
        Self::with(config, locks, Copies::Good, Flips::Good)
    }

    fn with(config: &str, locks: Locks, copies: Copies, flips: Flips) -> Self {
        let config = Config::parse(config, Path::new("bench")).unwrap();
        let layout = Layout {
            layout: "us".into(),
            ..Layout::default()
        };
        let keymap = greetlock_keys::compile(&layout).unwrap();
        let (stub, connection): (Stub, Connection) =
            Stub::start(&DISPLAYS, &keymap, locks, copies, flips);
        let (mailbox, inbox) = Mailbox::new().unwrap();
        // Nothing here asks it anything. PAM isn't started
        let nobody = |_: &str| Outcome::StartSession;
        let auth = Auth::Greetd(Greetd::start(mailbox.clone(), Message::Auth, nobody));
        let user = |(uid, name, full_name): (u32, &str, &str)| User {
            name: name.into(),
            full_name: full_name.into(),
            uid,
        };
        let users = [
            (1000, "alice", "Alice Adams"),
            (1001, "bob", "Bob Brown"),
            (1002, "carol", "Carol Clark"),
            (1003, "dave", "Dave Davis"),
            (1004, "erin", "Erin Evans"),
        ];
        let people = People {
            users: users.map(user).into(),
            selected: 0,
            own: Some("alice".into()),
            sessions: Vec::new(),
            session: 0,
            state: users::State::default(),
            from: None,
            asked: false,
            chosen: false,
        };
        let options = Options {
            config,
            files: Vec::new(),
            relock: false,
            waits: true,
            requests: None,
            progress: Box::new(|_| {}),
        };
        let pipes = (mailbox, inbox);
        let ui = Ui::on(connection, Mode::Lock, options, people, auth, pipes).unwrap();
        let mut bench = Self { ui, stub };
        for (output, display) in bench.ui.app.outputs.iter_mut().zip(DISPLAYS) {
            output.fractional = Some(display.scale);
        }
        bench.ui.stand_by().unwrap();
        bench.wait(PATIENCE, |app| !app.core.images.are_loading());
        if locks != Locks::Never {
            let ready = |o: &super::Output| {
                o.prelock
                    .as_ref()
                    .is_some_and(super::surface::Prelock::is_ready)
            };
            bench.wait(PATIENCE, |app| app.outputs.iter().all(ready));
        }
        bench
    }

    /// As if it had just been locked.
    fn locked(config: &str) -> Self {
        let mut bench = Self::new(config, Locks::Never);
        bench.capture();
        let qh = bench.ui.queue.handle();
        for id in bench.ids() {
            bench.app().add_view(id, &qh);
            let output = bench.app().outputs.iter_mut().find(|o| o.id == id).unwrap();
            let size = output.logical_size();
            output.view.as_mut().unwrap().size = size;
        }
        let app = bench.app();
        app.core.phase = Phase::Locked;
        app.core.locked_at = Some(Instant::now());
        app.core.state.motion.on_battery = false;
        // Until it has faded in
        for _ in 0..rounds(40) {
            bench.frame();
            std::thread::sleep(Duration::from_millis(10));
        }
        bench.app().core.shown = Some(Instant::now().checked_sub(Duration::from_secs(5)).unwrap());
        bench.frame();
        bench
    }

    fn app(&mut self) -> &mut App {
        &mut self.ui.app
    }

    fn ids(&self) -> Vec<u32> {
        self.ui.app.outputs.iter().map(|o| o.id).collect()
    }

    fn capture(&mut self) {
        let qh = self.ui.queue.handle();
        for id in self.ids() {
            self.app().start_capture(id, &qh);
        }
        self.wait(PATIENCE, |app| {
            let mut captures = app.outputs.iter().filter_map(|o| o.capture.as_ref());
            captures.all(super::capture::Capture::is_over)
        });
        self.app().finish_captures();
        assert!(self.ui.app.outputs.iter().all(|o| o.desktop.is_some()));
    }

    fn wait(&mut self, most: Duration, over: impl Fn(&App) -> bool) {
        self.ui.wait_until(Instant::now() + most, &over).unwrap();
        assert!(over(&self.ui.app), "it took longer than {most:?}");
    }

    /// Draws what there is to draw, as the loop does.
    fn draw(&mut self) -> Result<Sample, DrawError> {
        let (start, qh) = (Instant::now(), self.ui.queue.handle());
        self.app().tick(start);
        self.app().take_in(start)?;
        self.app().render(start, &qh)?;
        let cpu = start.elapsed();
        self.app().finish_drawing();
        Ok(Sample {
            cpu,
            all: start.elapsed(),
        })
    }

    /// The same for both displays, and waits until they may be drawn again.
    fn frame(&mut self) -> Sample {
        self.app().core.redraw();
        let sample = self.draw().unwrap();
        self.settle();
        assert_eq!(
            self.stub.commits().len(),
            DISPLAYS.len(),
            "not all was drawn"
        );
        sample
    }

    fn settle(&mut self) {
        self.wait(PATIENCE, |app| {
            let mut views = app.outputs.iter().filter_map(|o| o.view.as_ref());
            views.all(|view| !view.waiting)
        });
        // What they gave back
        let _ = self.ui.connection.roundtrip();
        self.ui.queue.dispatch_pending(&mut self.ui.app).unwrap();
    }

    /// Frames at the pace of the display. `prepare` runs before each and isn't measured.
    fn steady(&mut self, count: usize, mut prepare: impl FnMut(&mut Self, usize)) -> Vec<Sample> {
        self.paced(count, FRAME, &mut prepare)
    }

    /// Each after a pause, when the CPU and the GPU have slowed down.
    fn single(&mut self, count: usize, mut prepare: impl FnMut(&mut Self, usize)) -> Vec<Sample> {
        self.paced(count, pause(), &mut prepare)
    }

    fn paced(
        &mut self,
        count: usize,
        pace: Duration,
        prepare: &mut impl FnMut(&mut Self, usize),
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

    /// From a key that arrives until the picture that shows it is there.
    fn keys(&mut self, count: usize, pace: Duration, key: impl Fn(usize) -> u32) -> Vec<Sample> {
        let mut samples = Vec::new();
        for round in 0..rounds(count) {
            std::thread::sleep(pace);
            self.settle();
            self.stub.forget_commits();
            let before = self.ui.app.core.state.field.strokes;
            let caps_lock = self.ui.app.core.state.field.caps_lock;
            let start = Instant::now();
            self.stub.press(key(round));
            self.wait(PATIENCE, |app| {
                let field = &app.core.state.field;
                field.strokes != before || field.caps_lock != caps_lock
            });
            let waited = start.elapsed();
            let sample = self.draw().unwrap();
            samples.push(Sample {
                cpu: waited + sample.cpu,
                all: waited + sample.all,
            });
            self.settle();
            assert_eq!(
                self.stub.commits().len(),
                DISPLAYS.len(),
                "a key isn't seen"
            );
            self.rest();
        }
        samples
    }

    /// Draws until nothing moves any more.
    fn rest(&mut self) {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            let views = self.ui.app.outputs.iter().filter_map(|o| o.view.as_ref());
            if !views.into_iter().any(|view| view.dirty) && !self.ui.app.core.stale {
                break;
            }
            self.draw().unwrap();
            self.settle();
            std::thread::sleep(Duration::from_millis(5));
        }
        self.stub.forget_commits();
    }

    /// The frames of something that moves for so long after `start`.
    fn moving(&mut self, times: usize, long: u64, start: impl Fn(&mut Self, usize)) -> Vec<Sample> {
        let mut samples = Vec::new();
        for round in 0..times.min(rounds(times)) {
            std::thread::sleep(pause());
            start(self, round);
            let count =
                usize::try_from(Duration::from_millis(long).as_nanos() / FRAME.as_nanos()).unwrap();
            samples.extend(self.steady(count, |_, _| {}));
            self.rest();
        }
        samples
    }

    fn fade_in(&mut self) -> Vec<Sample> {
        self.moving(3, 200, |bench, _| bench.app().core.shown = None)
    }

    fn fade_out(&mut self) -> Vec<Sample> {
        let mut samples = Vec::new();
        for _ in 0..rounds(3) {
            std::thread::sleep(pause());
            self.app().core.phase = Phase::Leaving(Instant::now());
            samples.extend(self.steady(17, |_, _| {}));
            self.app().core.exit = None;
            self.app().core.phase = Phase::Locked;
            self.rest();
        }
        samples
    }

    fn wrong_password(&mut self) -> Vec<Sample> {
        self.moving(2, 400, |bench, _| {
            let core = &mut bench.app().core;
            core.auth_event(Event::Failure("Wrong password".into()));
        })
    }

    /// Another minute, or second.
    fn clock(&mut self) -> Vec<Sample> {
        self.single(5, |bench, round| {
            let since = Duration::from_secs(3600 * 24 * 365 + round as u64 * 61);
            bench.app().core.state.time = LocalTime::utc(since);
            bench.app().core.next_clock_after(Duration::from_secs(60));
        })
    }

    /// Somebody plugs in a display while the screen is locked. That happens in two steps, with an answer of the compositor
    /// in between: what the first picture needs is made ready, and then it is drawn.
    fn new_display(&mut self) -> [Vec<Sample>; 2] {
        let mut steps = [Vec::new(), Vec::new()];
        for round in (1..=5_u16).take(rounds(5)) {
            std::thread::sleep(pause());
            let (qh, id) = (self.ui.queue.handle(), self.ids()[1]);
            self.app().remove_view(id);
            self.settle();
            self.stub.forget_commits();
            // One that wasn't there yet
            let output = self.app().outputs.iter_mut().find(|o| o.id == id).unwrap();
            output.mode = (2560 - 4 * u32::from(round), 1440);
            output.known_size = None;
            output.fractional = Some(0.95 + 0.05 * f32::from(round));
            let start = Instant::now();
            self.app().add_view(id, &qh);
            self.app().prepare_view(id, start).unwrap();
            let cpu = start.elapsed();
            self.app().finish_drawing();
            let all = start.elapsed();
            steps[0].push(Sample { cpu, all });
            let output = self.app().outputs.iter_mut().find(|o| o.id == id).unwrap();
            let size = output.logical_size();
            output.view.as_mut().unwrap().size = size;
            steps[1].push(self.draw().unwrap());
            self.settle();
        }
        self.stub.forget_commits();
        steps
    }

    /// A picture from a file is there only now, as the disk was slow.
    fn late_picture(&mut self) -> Vec<Sample> {
        let mut samples = Vec::new();
        for _ in 0..rounds(4) {
            let sender = self.app().core.mailbox.clone();
            let general = &self.app().core.config.general;
            let images = Images::new(general, move |decoded| sender.send(Message::Image(decoded)));
            self.app().core.images = images;
            self.frame();
            assert!(self.app().core.images.are_loading());
            while self.app().core.images.are_loading() {
                let deadline = self.ui.app.deadline(Instant::now());
                self.ui.wait(deadline).unwrap();
                samples.push(self.draw().unwrap());
            }
            self.settle();
            self.stub.forget_commits();
        }
        samples
    }

    /// Goes to a stage and back, as clicks do.
    fn stages(&mut self, there: Stage, back: Stage) -> Vec<Sample> {
        self.moving(4, 330, |bench, round| {
            let stage = if round % 2 == 0 { there } else { back };
            bench.app().core.state.stage = stage;
            bench.app().core.redraw();
        })
    }

    /// Nothing changes: nothing may be drawn.
    fn is_still(&mut self) {
        self.rest();
        let end = Instant::now() + Duration::from_millis(500);
        self.app().core.next_clock_after(Duration::from_secs(60));
        self.app().core.said_shown = true;
        while Instant::now() < end {
            let deadline = self.ui.app.deadline(Instant::now()).unwrap_or(end).min(end);
            self.ui.wait(Some(deadline)).unwrap();
            self.draw().unwrap();
        }
        self.settle();
        assert_eq!(self.stub.commits().len(), 0, "a still screen draws");
    }
}

/// From the request until the first picture is there. Memory for a picture of each display takes a few milliseconds, then the
/// compositor makes it with its next frame, and nothing else is waited for. Two frames, and some for a slow start.
const LOCKING: Limit = Limit::Always(Duration::from_millis(24));

/// From the request to a lock screen in standby until its first picture is handed over for both displays. The stand-in for the
/// compositor draws at the pace of a display and copies the desktop along with a frame, but takes no time for either.
fn locking(report: &mut Report, name: &str, config: &str, limit: Limit) {
    let begins = format!("{name}: locking, the fade begins");
    let name = format!("{name}: locking");
    if !report.wants(&name) {
        return;
    }
    let (mut samples, mut second) = (Vec::new(), Vec::new());
    for _ in 0..rounds(5) {
        let mut bench = Bench::new(config, Locks::AsAsked);
        std::thread::sleep(pause());
        bench.settle();
        bench.stub.forget_commits();
        let start = Instant::now();
        bench.ui.begin().unwrap();
        let mut shown = Vec::new();
        while shown.len() < DISPLAYS.len() {
            assert!(start.elapsed() < PATIENCE, "it isn't locked");
            bench.ui.wait(Some(Instant::now() + FRAME)).unwrap();
            let (now, qh) = (Instant::now(), bench.ui.queue.handle());
            bench.app().render(now, &qh).unwrap();
            // Before the next ones are drawn
            let _ = bench.ui.connection.roundtrip();
            let commits = bench.stub.commits();
            shown.extend(commits.iter().filter(|c| c.locks).map(|c| c.at));
        }
        // The GPU was done before the lock was asked for
        let all = shown.iter().max().unwrap().duration_since(start);
        samples.push(Sample { cpu: all, all });
        // The first ones that are drawn
        bench.app().prepare_fade(Instant::now()).unwrap();
        bench.settle();
        second.push(bench.draw().unwrap());
        // Nobody is told that it is over: there is nothing to unlock
    }
    report.limited(&name, Some(limit), || samples);
    report.frame(&begins, || second);
}

fn typed(report: &mut Report, name: &str, bench: &mut Bench) {
    // The first one makes the field's memory, and takes the text away
    let letter = |round: usize| if round % 8 == 7 { ESCAPE } else { A };
    report.frame(&format!("{name}: a key after a pause"), || {
        bench.keys(4, pause(), letter)
    });
    let fast = Duration::from_millis(40);
    report.frame(&format!("{name}: a key while typing"), || {
        bench.keys(12, fast, letter)
    });
    let caps_lock = |_| CAPS_LOCK;
    report.frame(&format!("{name}: caps lock"), || {
        bench.keys(2, pause(), caps_lock)
    });
}

fn late(report: &mut Report, name: &str, config: &str) {
    let name = format!("{name}: it is there late");
    if report.wants(&name) {
        let mut bench = Bench::locked(config);
        report.frame(&name, || bench.late_picture());
    }
}

fn all(report: &mut Report, name: &str, config: &str) {
    if !report.wants_any(name) {
        return;
    }
    let mut bench = Bench::locked(config);
    typed(report, name, &mut bench);
    report.frame(&format!("{name}: fade in"), || bench.fade_in());
    report.frame(&format!("{name}: fade out"), || bench.fade_out());
    report.frame(&format!("{name}: shake"), || bench.wrong_password());
    report.frame(&format!("{name}: the clock changes"), || bench.clock());
    if report.wants(&format!("{name}: another display")) {
        let [ready, drawn] = bench.new_display();
        report.frame(&format!("{name}: another display is made ready"), || ready);
        report.frame(&format!("{name}: another display's first picture"), || {
            drawn
        });
    }
}

fn shader(report: &mut Report, shader: &str, resolution: f32) {
    let short = Path::new(shader).file_stem().unwrap().to_string_lossy();
    let name = format!("shader {short} {resolution:.1}");
    if !report.wants_any(&name) {
        return;
    }
    let mut bench = Bench::locked(&format!(
        "[general]\ntheme = \"dusk\"\n[[background]]\nshader = {shader:?}\nanimate = \"ac\"\nfps = 30\nresolution = {resolution:?}\n"
    ));
    let pace = Duration::from_millis(33);
    report.frame(&format!("{name}: moves"), || {
        bench.paced(45, pace, &mut |_, _| {})
    });
    report.frame(&format!("{name}: comes to rest"), || {
        bench.app().core.message(Message::Battery(true));
        let samples = bench.paced(45, pace, &mut |_, _| {});
        bench.app().core.message(Message::Battery(false));
        samples
    });
    let key = |_| A;
    report.frame(&format!("{name}: a key after a pause"), || {
        bench.keys(3, pause(), key)
    });
    report.frame(&format!("{name}: a key while typing"), || {
        bench.keys(8, Duration::from_millis(40), key)
    });
    report.frame(&format!("{name}: fade in"), || bench.fade_in());
}

fn read_fonts(texts: &[&str]) {
    let style = Style {
        family: "sans-serif",
        weight: 500,
        size: 20.0,
        color: Color::new(255, 255, 255, 255),
        align: Align::Center,
        shadow: None,
    };
    let mut fonts = Fonts::new(greetlock_fontconfig::find);
    for text in texts {
        fonts.draw(text, &style);
    }
}

/// Memory of the GPU is never shown before the compositor drew into it, whatever was there before.
#[test]
#[ignore = "mise run bench"]
fn bench_pictures_that_fail() {
    greetlock_bench::check_environment();
    let config = PLAIN;
    for copies in [Copies::Good, Copies::FailOnGpu, Copies::Fail, Copies::Never] {
        let mut bench = Bench::new(config, Locks::AsAsked);
        let gpu = matches!(&bench.ui.app.painter, super::Painter::Gl(gl) if gl.can_share());
        bench.stub.set_copies(copies);
        bench.ui.begin().unwrap();
        for output in &bench.ui.app.outputs {
            let picture = output.desktop.is_some();
            let good = matches!(copies, Copies::Good | Copies::FailOnGpu);
            assert_eq!(picture, good, "{copies:?}: a picture");
            let buffer = output.desktop_buffer.is_some();
            let first = output.view.as_ref().unwrap().first.is_some();
            let drawn = gpu && copies == Copies::Good;
            assert_eq!((buffer, first), (drawn, drawn), "{copies:?}: on the GPU");
        }
        assert!(bench.ui.app.lock.is_some(), "{copies:?}: it locks anyway");
        // Nothing of it stays
        bench.app().forget_desktop();
        let outputs = &bench.ui.app.outputs;
        assert!(
            outputs
                .iter()
                .all(|o| o.desktop.is_none() && o.desktop_buffer.is_none())
        );
    }
}

/// Without a fade from a picture of the desktop there is nothing to take one with: then a compositor can refuse that to the lock
/// screen. And where it does, it locks all the same.
#[test]
#[ignore = "mise run bench"]
fn bench_no_picture_is_asked_for_in_vain() {
    greetlock_bench::check_environment();
    let of_the_desktop = |stub: &Stub| {
        let mut bound = stub.bound();
        bound.retain(|name| name.contains("capture") || name.contains("screencopy"));
        bound
    };
    let gpu = |stub: &Stub| {
        let bound = stub.bound();
        bound.iter().filter(|n| n.contains("dmabuf")).count()
    };
    let locked = |lock: &str, copies: Copies| {
        let config = format!("{PLAIN}{lock}");
        let mut bench = Bench::with(&config, Locks::AsAsked, copies, Flips::Good);
        bench.ui.begin().unwrap();
        bench.wait(PATIENCE, |app| app.core.phase == Phase::Locked);
        bench
    };
    // The driver of the GPU asks for it too
    let with_pictures = locked("", Copies::Good);
    assert_eq!(of_the_desktop(&with_pictures.stub).len(), 3);
    let most = gpu(&with_pictures.stub);
    for fade in ["compositor", "none"] {
        let lock = format!("[lock]\nfade = \"{fade}\"\n");
        let bench = locked(&lock, Copies::Good);
        assert_eq!(of_the_desktop(&bench.stub), [""; 0], "with {fade}");
        assert!(most == 0 || gpu(&bench.stub) == most - 1, "with {fade}");
        let blurred = format!("{lock}[[background]]\npath = \"screenshot\"\n");
        assert_eq!(
            of_the_desktop(&locked(&blurred, Copies::Good).stub).len(),
            3
        );
        locked(&lock, Copies::NotOffered);
    }
    locked("", Copies::NotOffered);
}

/// A frame that begins before the end of the fade and is drawn after it still has the desktop in it: there is another one.
#[test]
#[ignore = "mise run bench"]
fn bench_the_last_frame_is_without_the_desktop() {
    greetlock_bench::check_environment();
    let mut bench = Bench::locked(PLAIN);
    let fade = Duration::from_millis(bench.ui.app.core.config.animation.fade_in.ms.into());
    let (qh, begins) = (
        bench.ui.queue.handle(),
        Instant::now().checked_sub(fade / 2),
    );
    bench.app().core.shown = begins.unwrap().checked_sub(fade / 4);
    bench.app().core.redraw();
    // It takes this long until the first display is drawn
    std::thread::sleep(fade / 2);
    bench.app().render(begins.unwrap(), &qh).unwrap();
    bench.settle();
    let is_over = |app: &App| {
        let mut views = app.outputs.iter().filter_map(|o| o.view.as_ref());
        views.all(|view| !view.shows_desktop)
    };
    assert!(!is_over(&bench.ui.app), "it was drawn as if it was later");
    bench.app().render(Instant::now(), &qh).unwrap();
    assert!(is_over(&bench.ui.app), "the desktop stays");
}

/// Others may switch to somebody else or let the machine sleep once it is said that the lock screen is there. That counts
/// from when the displays show it without the desktop. Until then the last frame of the fade is on them, although the
/// compositor has drawn the next one and says so.
#[test]
#[ignore = "mise run bench"]
fn bench_it_is_there_once_the_displays_show_it() {
    greetlock_bench::check_environment();
    let config = PLAIN;
    let faded_in = |flips: Flips| {
        let mut bench = Bench::with(config, Locks::AsAsked, Copies::Good, flips);
        bench.ui.begin().unwrap();
        bench.wait(PATIENCE, |app| app.core.phase == Phase::Locked);
        let start = Instant::now();
        let faded = |app: &App| {
            let mut views = app.outputs.iter().filter_map(|o| o.view.as_ref());
            app.core.shown.is_some() && views.all(|view| !view.shows_desktop && !view.waiting)
        };
        while !faded(&bench.ui.app) {
            assert!(start.elapsed() < PATIENCE, "it doesn't fade in");
            // There is a time after which nothing is waited for, however slow this machine is
            bench.app().core.locked_at = Some(Instant::now());
            bench.draw().unwrap();
            bench.ui.wait(Some(Instant::now() + FRAME)).unwrap();
        }
        bench
    };
    let turns = |bench: &mut Bench, count: usize| {
        for _ in 0..count {
            bench.app().core.locked_at = Some(Instant::now());
            bench.draw().unwrap();
            bench.ui.wait(Some(Instant::now() + FRAME)).unwrap();
        }
        bench.ui.app.core.said_shown
    };
    let mut bench = faded_in(Flips::Held);
    assert!(!turns(&mut bench, 10), "the displays don't show it yet");
    // Something else took its place: another one is drawn, although nothing changes
    bench.stub.forget_commits();
    bench.stub.set_flips(Flips::Discarded);
    assert!(!turns(&mut bench, 10), "the displays never showed it");
    assert!(!bench.stub.commits().is_empty(), "nothing else is drawn");
    bench.stub.set_flips(Flips::Good);
    assert!(turns(&mut bench, 10), "the displays show it");
    // Where nobody can ask, what the compositor drew has to do
    let mut bench = faded_in(Flips::NotOffered);
    assert!(turns(&mut bench, 10), "the compositor drew it");
}

/// With a compositor that shows the desktop behind a translucent lock screen: once it said that the screen is locked, nothing
/// of the desktop is ever visible again. No password counts before that, and others may let the machine sleep after it.
#[test]
#[ignore = "mise run bench"]
fn bench_a_fade_is_over_before_it_is_locked() {
    greetlock_bench::check_environment();
    let config = &format!("{PLAIN}[lock]\nfade = \"compositor\"\n");
    let mut bench = Bench::new(config, Locks::OnceCovered);
    bench.ui.begin().unwrap();
    let (start, mut pictures, mut still) = (Instant::now(), Vec::new(), 0);
    // Until it is locked and nothing moves any more. How long that takes depends on the machine
    while still < 40 || bench.ui.app.core.phase != Phase::Locked {
        assert!(start.elapsed() < Duration::from_secs(60), "never locked");
        let next = Instant::now() + Duration::from_millis(5);
        bench.ui.wait(Some(next)).unwrap();
        let (now, qh) = (Instant::now(), bench.ui.queue.handle());
        bench.app().tick(now);
        bench.app().render(now, &qh).unwrap();
        bench.ui.flush().unwrap();
        bench.app().prepare_fade(now).unwrap();
        let new = bench.stub.commits().into_iter().filter(|c| c.locks);
        let before = pictures.len();
        pictures.extend(new);
        still = if pictures.len() == before {
            still + 1
        } else {
            0
        };
    }
    let mut after = pictures.iter().filter(|c| c.locked);
    assert!(
        after.all(|c| c.covers),
        "locked, and the desktop is visible"
    );
    assert!(
        pictures.first().is_some_and(|c| !c.covers),
        "it doesn't fade in"
    );
}

#[test]
#[ignore = "mise run bench"]
fn bench() {
    greetlock_bench::check_environment();
    let wallpaper = greetlock_bench::picture("wallpaper", 3840, 2400);
    let portrait = greetlock_bench::picture("portrait", 1024, 1024);
    let mut report =
        Report::new("The lock screen, both displays in one go: 2560x1600 and 2560x1440");

    locking(&mut report, "plain", PLAIN, LOCKING);
    let fades = format!("{PLAIN}[lock]\nfade = \"compositor\"\n");
    // Well below a frame, so nothing was waited for. Now and then the machine alone takes longer than that
    let at_once = Limit::Usually(Duration::from_millis(3));
    locking(&mut report, "the compositor fades", &fades, at_once);
    all(&mut report, "plain", PLAIN);
    {
        let config = format!(
            "{PLAIN}[[background]]\npath = {wallpaper:?}\nblur = {{ passes = 3, size = 8 }}\n"
        );
        locking(&mut report, "blurred wallpaper", &config, LOCKING);
        all(&mut report, "blurred wallpaper", &config);
        late(&mut report, "blurred wallpaper", &config);
        let config = format!("{PLAIN}[[background]]\npath = {wallpaper:?}\n");
        late(&mut report, "wallpaper", &config);
    }
    let dusk = format!("[general]\ntheme = \"dusk\"\navatars = [{portrait:?}]\n");
    locking(&mut report, "dusk", &dusk, LOCKING);
    all(&mut report, "dusk", &dusk);
    // Blurs what is behind a card, again for each frame
    all(&mut report, "rain", "[general]\ntheme = \"rain\"\n");
    if report.wants("dusk: everybody appears") || report.wants("dusk: a message in another script")
    {
        let mut bench = Bench::locked(&dusk);
        report.frame("dusk: everybody appears", || {
            bench.stages(Stage::Choosing, Stage::Asking)
        });
        // Letters that the font doesn't have. The files of the fonts that do are read before: how long that takes is up to
        // the disk
        let messages = [
            "密码错误",
            "パスワード",
            "비밀번호",
            "รหัสผ่าน",
            "пароль 🔒",
            "الرقم",
        ];
        read_fonts(&messages);
        report.frame("dusk: a message in another script", || {
            bench.single(messages.len(), |bench, round| {
                bench.app().core.state.variables.info = messages[round].into();
                bench.app().core.state.field.status = Status::Ready;
            })
        });
        bench.is_still();
    }
    let mut shaders = [
        "arcade", "aurora", "dunes", "glow", "ink", "lagoon", "orbit", "poster", "rain", "terminal",
    ]
    .map(str::to_owned)
    .to_vec();
    // More of them, to look at before using them
    if let Some(folder) = std::env::var_os("GREETLOCK_BENCH_SHADERS") {
        let files = std::fs::read_dir(folder).unwrap().flatten();
        let mut files: Vec<_> = files
            .map(|f| f.path().to_string_lossy().into_owned())
            .collect();
        files.sort();
        shaders.extend(files);
    }
    for name in shaders {
        for resolution in [1.0, 0.5] {
            shader(&mut report, &name, resolution);
        }
    }
    let config = format!("{PLAIN}renderer = \"cpu\"\n[[background]]\npath = {wallpaper:?}\n");
    all(&mut report, "without a GPU", &config);
    late(&mut report, "without a GPU: the wallpaper", &config);
    let config = config + "blur = { passes = 3, size = 8 }\n";
    late(&mut report, "without a GPU: the blurred wallpaper", &config);
    report.end();
}
