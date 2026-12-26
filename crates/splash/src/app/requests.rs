//! What others tell the splash, see `protocol`.

use std::path::Path;

use super::{App, Phase};
use crate::control::Asked;
use crate::prompts::Prompt;
use crate::protocol::{DONE, NO_ANSWER, REFUSED, Request};
use crate::times;

impl App {
    pub(super) fn asked(&mut self, asked: Asked) {
        let Asked {
            client,
            pid,
            root,
            request,
        } = asked;
        tracing::debug!("client {client}, process {pid:?}: {request:?}");
        let before = self.phase;
        let reply = match request {
            // Others may only say that the login screen is there
            Request::Quit { .. } if self.news.over.is_some() => {
                self.over();
                DONE
            }
            _ if !root => REFUSED,
            Request::Password(message) | Request::Question(message)
                if self.phase != Phase::Shown =>
            {
                tracing::warn!("nobody can see the question {message:?}");
                REFUSED
            }
            Request::Password(message) => return self.question(client, pid, &message, false),
            Request::Question(message) => return self.question(client, pid, &message, true),
            Request::Cached => NO_ANSWER,
            Request::Message(text) => {
                self.message(&text);
                DONE
            }
            Request::HideMessage(text) => {
                if self.state.variables.info == text {
                    self.message("");
                }
                DONE
            }
            Request::NewRoot(path) => match new_root(Path::new(&path)) {
                Ok(()) => {
                    self.in_real_system = true;
                    // The one of the image can be older
                    self.times.learn(Path::new(times::FILE));
                    DONE
                }
                Err(error) => {
                    tracing::error!("can't change the root to {path}: {error}");
                    REFUSED
                }
            },
            Request::Deactivate => {
                self.hand_over();
                DONE
            }
            Request::Reactivate | Request::Show => {
                self.activate();
                DONE
            }
            Request::Quit { retain: true } => {
                self.cards.leave_pictures();
                self.over();
                DONE
            }
            Request::Quit { retain: false } => {
                self.quit();
                DONE
            }
            Request::Ping
            | Request::Mode(_)
            | Request::Progress(_)
            | Request::Hide
            | Request::Ignored(_) => DONE,
            // It never takes one
            Request::HasTerminal => REFUSED,
            Request::Unknown(command) => {
                tracing::warn!("there is no request {command:?}");
                REFUSED
            }
        };
        self.control.reply(client, reply);
        // `plymouth --wait` waits for the end of the connection, and the login screen for that
        if self.phase == Phase::Inactive && before == Phase::Shown {
            self.control.close_all();
        }
    }

    fn question(&mut self, client: u64, pid: Option<i32>, message: &str, echo: bool) {
        self.asked += 1;
        let message = if message.is_empty() {
            "Password"
        } else {
            message
        };
        let mut prompt = Prompt::of_client(client, self.asked, pid, message);
        prompt.echo = echo;
        self.questions.push(prompt);
    }

    fn message(&mut self, text: &str) {
        text.clone_into(&mut self.state.variables.info);
        self.redraw();
    }

    pub(super) fn deactivate(&mut self) {
        if self.phase == Phase::Shown {
            self.phase = Phase::Inactive;
            self.keyboards.close();
            self.cards.deactivate();
        }
    }

    fn activate(&mut self) {
        if self.phase == Phase::Inactive {
            self.phase = Phase::Shown;
            self.control.for_all = false;
            self.news.over = None;
            self.cards.activate();
            self.find_displays(None);
            self.keyboards.find();
            self.keys_changed();
            self.next_prompt();
        }
    }
}

/// What is there afterwards comes from the new root, except for what is open.
fn new_root(path: &Path) -> std::io::Result<()> {
    rustix::process::chdir(path)?;
    rustix::process::chroot(".")?;
    Ok(rustix::process::chdir("/")?)
}
