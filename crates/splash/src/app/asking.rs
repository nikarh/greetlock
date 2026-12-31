//! The field: which question it shows, and what became of the answers.

use std::io;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use greetlock_scene::config::Stage;
use greetlock_scene::scene::Status;
use zeroize::Zeroize;

use super::App;
use crate::prompts::{self, From, Prompt};

/// An answer that whoever asked is still checking.
pub struct Answered {
    id: String,
    pid: Option<i32>,
    message: String,
    /// How many characters of it are on the screen
    typed: usize,
    /// Readable once they are gone
    pub process: OwnedFd,
}

impl App {
    pub(super) fn typed(&mut self) {
        let silent = self.prompt.as_ref().is_some_and(|p| p.silent);
        let shown = self.reveal || self.prompt.as_ref().is_some_and(|p| p.echo);
        let text = || String::from_utf8_lossy(self.secret.bytes()).into_owned();
        if let Some(mut before) = self.state.field.shown.take() {
            before.zeroize();
            for screen in self.cards.screens() {
                screen.content.scene.forget_shown();
            }
        }
        self.state.field.shown = (shown && !silent && !self.secret.is_empty()).then(text);
        self.state.field.typed = match self.answered.last() {
            // They stay while they are checked
            Some(answered) if self.state.field.status == Status::Checking => answered.typed,
            _ if silent => 0,
            _ => self.secret.count(),
        };
    }

    pub(super) fn answer(&mut self) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        if self.secret.is_empty() && self.config.general.ignore_empty {
            self.prompt = Some(prompt);
            return;
        }
        let typed = self.state.field.typed;
        // Before it can be gone and somebody else has its number
        let process = prompt.process();
        let sent = match &prompt.from {
            From::Socket(path) => prompts::send(path, &self.secret),
            From::Client(client) => {
                self.questions.retain(|q| q.id != prompt.id);
                let sent = self.control.answer(*client, &self.secret);
                sent.then_some(())
                    .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))
            }
        };
        self.secret.clear();
        self.reveal = false;
        self.typed();
        match sent {
            Ok(()) => {
                // Without knowing who asked there is nothing to wait for
                if let Some(process) = process {
                    self.answered.push(Answered {
                        id: prompt.id,
                        pid: prompt.pid,
                        message: prompt.message,
                        typed,
                        process,
                    });
                }
                self.next_prompt();
            }
            Err(error) => {
                tracing::error!("the answer didn't arrive: {error}");
                self.prompt = Some(prompt);
                self.failed("It didn't arrive, try again");
            }
        }
    }

    /// Who got an answer is gone: it was right, or they gave up.
    pub(super) fn checked(&mut self, answered: usize) {
        self.answered.remove(answered);
        if self.answered.is_empty() && self.prompt.is_none() {
            self.show_prompt(None);
        }
    }

    /// Looks at who asks now.
    pub(super) fn next_prompt(&mut self) {
        let control = &self.control;
        self.questions.retain(|question| match question.from {
            From::Client(client) => control.is_open(client),
            From::Socket(_) => false,
        });
        let mut open = self.prompts.read();
        open.extend(self.questions.iter().cloned());
        // The file of a question is still there for a moment after the answer
        open.retain(|prompt| self.answered.iter().all(|a| a.id != prompt.id));
        let current = self.prompt.take();
        if let Some(current) = current {
            if open.iter().any(|prompt| prompt.id == current.id) {
                self.prompt = Some(current);
                return;
            }
            // Somebody else answered it, or it is too late. What was typed isn't meant for the next one
            self.secret.clear();
        }
        self.show_prompt(open.into_iter().next());
    }

    fn show_prompt(&mut self, prompt: Option<Prompt>) {
        // Who asks the same again didn't like the answer. Another question, such as for the passphrase after too many wrong
        // PINs, speaks for itself
        let asked = prompt.as_ref().and_then(|p| p.pid);
        let same = |a: &Answered| prompt.as_ref().is_some_and(|p| p.message == a.message);
        let mut wrong = false;
        self.answered.retain(|answered| {
            let checked = answered.pid.is_some() && answered.pid == asked;
            wrong |= checked && same(answered);
            !checked
        });

        // The question stays while its answer is checked
        let checked = self.answered.last().map(|a| a.message.as_str());
        let message = prompt.as_ref().map(|p| p.message.as_str()).or(checked);
        let message = message.unwrap_or_default().trim_end_matches(':').to_owned();
        self.state.variables.prompt = message;
        let checking = prompt.is_none() && !self.answered.is_empty();
        self.state.field.hidden = prompt.is_none() && !checking;
        self.state.stage = if self.state.field.hidden {
            Stage::Idle
        } else {
            Stage::Asking
        };
        self.state.field.status = if checking {
            Status::Checking
        } else {
            Status::Ready
        };
        self.failed_until = None;
        self.state.variables.error.clear();
        self.reveal = false;
        self.prompt = prompt;
        // The bar and the step give way to it, or come back, in the same picture
        self.news_changed();
        self.show_message();
        self.typed();
        self.redraw();
        if wrong {
            self.failed("Wrong, try again");
        }
    }

    fn failed(&mut self, error: &str) {
        self.state.field.status = Status::Failed;
        self.state.field.failures += 1;
        self.state.variables.error = error.into();
        let timeout = Duration::from_millis(self.config.general.fail_timeout);
        self.failed_until = Some(Instant::now() + timeout);
        self.typed();
        self.redraw();
    }

    pub(super) fn forget_failure(&mut self) {
        self.failed_until = None;
        if self.state.field.status == Status::Failed {
            self.state.field.status = Status::Ready;
            // Otherwise it stays for the rest of the boot
            self.state.variables.error.clear();
            self.redraw();
        }
    }
}
