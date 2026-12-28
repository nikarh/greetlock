//! When the displays are turned off because nobody is there, and when they are on again. How that is done is up to
//! `wayland` and `direct`.

use std::time::{Duration, Instant};

use greetlock_scene::config::DisplayOff;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    On,
    Off,
    /// Turned on again, but there was no picture yet
    Waking,
}

pub struct Displays {
    off_after: DisplayOff,
    /// None: nobody has said it yet
    pub on_battery: Option<bool>,
    /// When somebody did something, or there was something new to read. None: the screen isn't locked yet
    quiet_since: Option<Instant>,
    /// Another session is on them, and what they do is up to that one
    away: bool,
    /// One has just unlocked the screen. Then they have to be on, whoever turned them off
    pub finger: bool,
    state: State,
}

impl Displays {
    pub fn new(off_after: DisplayOff) -> Self {
        Self {
            off_after,
            on_battery: None,
            quiet_since: None,
            away: false,
            finger: false,
            state: State::On,
        }
    }

    /// Nobody can turn them off here.
    pub fn never(&mut self) {
        self.off_after = DisplayOff::NEVER;
    }

    /// Whether they are ever turned off.
    pub fn go_off(&self) -> bool {
        self.off_after != DisplayOff::NEVER
    }

    /// The screen is locked, or the login screen is there.
    pub fn start(&mut self, now: Instant) {
        self.quiet_since = Some(now);
    }

    fn off_after(&self) -> Option<Duration> {
        let DisplayOff { ac, battery } = self.off_after;
        let seconds = match self.on_battery {
            Some(true) => battery,
            Some(false) => ac,
            // The longer one
            None if ac == 0 || battery == 0 => 0,
            None => ac.max(battery),
        };
        (seconds > 0).then(|| Duration::from_secs(seconds.into()))
    }

    /// When they are turned off if nothing happens until then.
    pub fn deadline(&self) -> Option<Instant> {
        if self.away || self.state == State::Off {
            return None;
        }
        self.quiet_since?.checked_add(self.off_after()?)
    }

    pub fn turn_off(&mut self, now: Instant) -> bool {
        let over = self.deadline().is_some_and(|deadline| now >= deadline);
        if over {
            self.state = State::Off;
        }
        over
    }

    pub fn are_off(&self) -> bool {
        self.state == State::Off
    }

    /// The first picture since they were turned on isn't there yet.
    pub fn are_waking(&self) -> bool {
        self.state == State::Waking
    }

    /// Somebody is there, or there is something to read. Returns whether they were off.
    pub fn stay_on(&mut self, now: Instant) -> bool {
        if let Some(since) = &mut self.quiet_since {
            *since = now;
        }
        let off = self.are_off();
        if off {
            self.state = State::Waking;
        }
        off
    }

    /// There is a picture on one of them. Returns whether it is the first one since they were off.
    pub fn show(&mut self) -> bool {
        let first = self.are_waking();
        if first {
            self.state = State::On;
        }
        first
    }

    /// Another session comes to them, or this one back. Returns whether it is back.
    pub fn turn(&mut self, away: bool) -> bool {
        std::mem::replace(&mut self.away, away) && !away
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AC: Duration = Duration::from_mins(10);
    const BATTERY: Duration = Duration::from_mins(1);

    fn locked(on_battery: Option<bool>, ac: u32, battery: u32) -> (Displays, Instant) {
        let (mut displays, now) = (Displays::new(DisplayOff { ac, battery }), Instant::now());
        displays.on_battery = on_battery;
        displays.start(now);
        (displays, now)
    }

    #[test]
    fn go_off_when_nobody_is_there() {
        for (on_battery, time) in [(Some(false), AC), (Some(true), BATTERY), (None, AC)] {
            let (mut displays, start) = locked(on_battery, 600, 60);
            assert_eq!(displays.deadline(), Some(start + time));
            let key = start + time.checked_sub(Duration::from_secs(1)).unwrap();
            assert!(!displays.turn_off(key));
            assert!(!displays.stay_on(key));
            assert!(!displays.turn_off(start + time));
            assert!(displays.turn_off(key + time));
            assert!(displays.are_off());
            assert_eq!(displays.deadline(), None, "nothing else to do");

            let key = key + time * 2;
            assert!(displays.stay_on(key));
            assert!(!displays.are_off() && displays.are_waking());
            assert!(displays.show() && !displays.show());
            assert_eq!(displays.deadline(), Some(key + time));
        }
    }

    #[test]
    fn another_time_counts_from_the_same_moment() {
        let (mut displays, start) = locked(Some(false), 600, 60);
        let unplugged = start + Duration::from_mins(5);
        assert!(!displays.turn_off(unplugged));
        displays.on_battery = Some(true);
        assert!(displays.turn_off(unplugged));
        // The cable is nobody who wants to see something: the light may have come back in the middle of the night
        displays.on_battery = Some(false);
        assert!(displays.are_off());

        let (mut displays, start) = locked(Some(true), 600, 60);
        displays.on_battery = Some(false);
        assert_eq!(displays.deadline(), Some(start + AC));
    }

    #[test]
    fn never() {
        let later = Instant::now() + Duration::from_hours(100);
        for (on_battery, ac, battery) in [
            (Some(false), 0, 60),
            (Some(true), 600, 0),
            (None, 0, 60),
            (None, 600, 0),
        ] {
            let (mut displays, _) = locked(on_battery, ac, battery);
            assert!(displays.go_off() && !displays.turn_off(later));
        }
        let (mut displays, _) = locked(Some(true), 600, 60);
        displays.never();
        assert!(!displays.go_off() && !displays.turn_off(later));
        // In standby
        assert!(!Displays::new(DisplayOff::default()).turn_off(later));
    }

    #[test]
    fn those_of_another_session_are_left_alone() {
        let (mut displays, start) = locked(Some(true), 600, 60);
        assert!(!displays.turn(false), "it was there all the time");
        assert!(!displays.turn(true));
        assert!(!displays.turn_off(start + AC));
        assert!(displays.turn(false));
        displays.stay_on(start + AC);
        assert_eq!(displays.deadline(), Some(start + AC + BATTERY));
    }
}
