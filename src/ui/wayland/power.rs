//! Turns the displays off and on, where the compositor lets others do that (wlr-output-power-management).
//!
//! What was asked for stays when the one who asked is gone. So whoever takes over the lock turns them on again, and there
//! is something to turn a display on with only as long as it is off.

use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1},
};

use super::App;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// The compositor has to say whether all of them are off
    Asking,
    /// To be turned on if it is off, once the compositor says so
    Lighting,
    /// To be turned off if it is on
    Darkening,
    /// It was off already, and whoever wanted that may still want it
    Theirs,
    /// Asked to turn it off
    Asked,
    Off,
    /// Somebody else turned it on again, but there is no picture yet
    On,
    /// It can't be turned off
    Refused,
}

pub struct Power {
    control: ZwlrOutputPowerV1,
    state: State,
}

impl Drop for Power {
    fn drop(&mut self) {
        self.control.destroy();
    }
}

impl App {
    fn power(&self, output: &WlOutput, id: u32, state: State) -> Option<Power> {
        let manager = self.globals.power.as_ref()?;
        let control = manager.get_output_power(output, &self.qh, id);
        Some(Power { control, state })
    }

    /// Turns on what a greetlock left off that crashed. With nothing to turn off that wasn't one, and whoever did it turns
    /// them on.
    pub fn light_displays(&mut self) {
        if self.core.displays.go_off() {
            for index in 0..self.outputs.len() {
                self.start_power(index, State::Lighting);
            }
        }
    }

    /// Turns on all displays if all are off, whoever did that: a finger unlocked the screen, and no key says to anybody
    /// that somebody is there.
    fn light_if_dark(&mut self) {
        for index in 0..self.outputs.len() {
            self.start_power(index, State::Asking);
        }
    }

    /// The compositor hasn't said everything yet that it was asked for before the end.
    pub fn is_asking(&self) -> bool {
        let mut powers = self.outputs.iter().filter_map(|o| o.power.as_ref());
        powers.any(|power| power.state == State::Asking)
    }

    fn answered(&mut self) {
        if self.is_asking() {
            return;
        }
        let powers = || self.outputs.iter().filter_map(|o| o.power.as_ref());
        if powers().all(|power| power.state == State::Theirs) {
            for power in powers() {
                power.control.set_mode(Mode::On);
            }
        }
        for output in &mut self.outputs {
            output.power = None;
        }
    }

    fn start_power(&mut self, index: usize, state: State) {
        if let Some(output) = self.outputs.get(index) {
            let power = self.power(&output.output, output.id, state);
            if let Some(output) = self.outputs.get_mut(index) {
                output.power = power;
            }
        }
    }

    /// Off or on, as `core` wants them now.
    pub fn turn_displays(&mut self) {
        let off = self.core.displays.are_off();
        let finger = std::mem::take(&mut self.core.displays.finger);
        if finger && self.off.is_none() {
            return self.light_if_dark();
        }
        if off == self.off.is_some() {
            return;
        }
        if off {
            // Something lies on the keyboard
            self.repeat = None;
            self.off = Some(self.outputs.iter().map(|o| o.name.name.clone()).collect());
            for index in 0..self.outputs.len() {
                self.start_power(index, State::Darkening);
            }
            return;
        }
        self.off = None;
        let power = |state: State| move |power: &Power| power.state == state;
        // Where all of them were off already, nobody would see anything
        let all = self
            .outputs
            .iter()
            .filter_map(|o| o.power.as_ref())
            .all(power(State::Theirs));
        for output in &mut self.outputs {
            let Some(power) = output.power.take() else {
                continue;
            };
            if power.state != State::Refused && (all || power.state != State::Theirs) {
                power.control.set_mode(Mode::On);
            }
            // The next picture is there as soon as it is on, not only after the last one
            if let Some(view) = &mut output.view {
                (view.waiting, view.dirty) = (false, true);
            }
        }
    }

    /// A display that is new. Some that are off say that they are gone, and come back: those stay as they were. Any
    /// other one has somebody next to it.
    pub fn display_came(&mut self, id: u32) {
        if !self.core.displays.go_off() {
            return;
        }
        let Some(index) = self.outputs.iter().position(|o| o.id == id) else {
            return;
        };
        let known = |off: &Vec<String>| {
            let output = self.outputs.get(index);
            output.is_some_and(|output| off.contains(&output.name.name))
        };
        if self.off.as_ref().is_some_and(known) {
            self.start_power(index, State::Asked);
            let output = self.outputs.get(index);
            if let Some(power) = output.and_then(|o| o.power.as_ref()) {
                power.control.set_mode(Mode::Off);
            }
            return;
        }
        // The compositor may remember that it was off when it was here last
        self.start_power(index, State::Lighting);
        self.core.stay_on();
    }

    /// Nobody could see anything when what comes now was pressed: the compositor has said of all displays that they are
    /// off. Until then a key was pressed in front of the picture, however late it gets here.
    pub fn is_dark(&self) -> bool {
        let mut powers = self.outputs.iter().filter_map(|o| o.power.as_ref());
        self.core.displays.are_off()
            && !powers.any(|power| {
                matches!(
                    power.state,
                    State::Darkening | State::Asked | State::Refused
                )
            })
    }

    /// The compositor drew a frame, so this display is on.
    pub fn display_shows(&mut self, id: u32) {
        self.core.displays_show();
        let on = |output: &&super::Output| {
            let power = output.power.as_ref();
            output.id == id && power.is_some_and(|power| power.state == State::On)
        };
        if self.outputs.iter().any(|output| on(&output)) {
            self.core.stay_on();
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, u32> for App {
    fn event(
        app: &mut Self,
        control: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = app.outputs.iter_mut().find(|o| o.id == *id) else {
            return;
        };
        let Some(power) = output.power.as_mut().filter(|p| p.control == *control) else {
            return;
        };
        tracing::debug!("{}: {event:?} while {:?}", output.name.name, power.state);
        match event {
            zwlr_output_power_v1::Event::Mode {
                mode: WEnum::Value(mode),
            } => match (power.state, mode) {
                (State::Asking, mode) => {
                    power.state = if mode == Mode::Off {
                        State::Theirs
                    } else {
                        State::On
                    };
                    app.answered();
                }
                (State::Lighting, mode) => {
                    if mode == Mode::Off {
                        control.set_mode(Mode::On);
                    }
                    output.power = None;
                }
                (State::Darkening, Mode::On) => {
                    control.set_mode(Mode::Off);
                    power.state = State::Asked;
                }
                (State::Darkening, _) => power.state = State::Theirs,
                (State::Asked | State::On, Mode::Off) => power.state = State::Off,
                (State::Off | State::Theirs, Mode::On) => {
                    // A key that did this comes after it, and before the frame that says that the display shows something
                    power.state = State::On;
                    if let Some(view) = &mut output.view {
                        (view.waiting, view.dirty) = (false, true);
                    }
                }
                _ => {}
            },
            zwlr_output_power_v1::Event::Failed => {
                let asking = power.state == State::Asking;
                if power.state == State::Lighting {
                    output.power = None;
                } else {
                    power.state = State::Refused;
                }
                if asking {
                    app.answered();
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(App: ZwlrOutputPowerManagerV1);
