//! Telling logind whether the session is locked. The login screen and others go by it, so it is told again if that fails.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::login1;

const PAUSE: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(5);
/// The process has to end after unlocking, so that there can be another lock screen
const PATIENCE: Duration = Duration::from_secs(3);

/// logind answers in about a millisecond. If it doesn't, unlocking goes on without it.
const ANSWER: Duration = Duration::from_millis(100);

/// What logind is told about a session, from the lock on.
pub struct Hint {
    words: Sender<bool>,
    tried: Receiver<bool>,
    thread: JoinHandle<()>,
    is_unlocked: bool,
}

impl Hint {
    pub fn start() -> Self {
        let (words, told) = mpsc::channel();
        let (say_tried, tried) = mpsc::channel();
        // On one thread, so that the last word is the right one
        let thread = std::thread::spawn(move || {
            tell(&told, |locked| {
                let result = login1::set_locked(locked);
                let _ = say_tried.send(locked);
                result
            });
        });
        let _ = words.send(true);
        Self {
            words,
            tried,
            thread,
            is_unlocked: false,
        }
    }

    /// logind knows it when this returns, unless it doesn't answer.
    pub fn say_unlocked(&mut self) {
        if std::mem::replace(&mut self.is_unlocked, true) {
            return;
        }
        let _ = self.words.send(false);
        let deadline = Instant::now() + ANSWER;
        let left = || deadline.saturating_duration_since(Instant::now());
        while matches!(self.tried.recv_timeout(left()), Ok(true)) {}
    }

    /// Until logind knows the last word, or that has failed for long.
    pub fn end(self) {
        drop(self.words);
        let _ = self.thread.join();
    }
}

/// Says the last of the `words` until that works. Returns once nobody can say another one, and the last one is told.
fn tell<E: std::fmt::Display>(words: &Receiver<bool>, set: impl Fn(bool) -> Result<(), E>) {
    let mut word = words.recv().ok();
    while let Some(locked) = word {
        word = tell_one(locked, words, &set);
    }
}

/// Returns the next one.
fn tell_one<E: std::fmt::Display>(
    locked: bool,
    words: &Receiver<bool>,
    set: impl Fn(bool) -> Result<(), E>,
) -> Option<bool> {
    let start = Instant::now();
    let mut pause = PAUSE;
    while let Err(error) = set(locked) {
        if pause == PAUSE {
            let state = if locked { "locked" } else { "unlocked" };
            tracing::warn!("can't tell logind that the session is {state}, trying again: {error}");
        }
        match words.recv_timeout(pause) {
            Ok(newer) => return Some(newer),
            Err(RecvTimeoutError::Timeout) => {}
            // It ends without having unlocked, and the next lock screen says the same
            Err(RecvTimeoutError::Disconnected) if locked => return None,
            Err(RecvTimeoutError::Disconnected) => {
                if start.elapsed() > PATIENCE {
                    tracing::warn!("logind still says that the session is locked");
                    return None;
                }
                std::thread::sleep(pause);
            }
        }
        pause = (pause * 2).min(LONGEST);
    }
    words.recv().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// What logind knows in the end if telling it fails a few times.
    fn told(words: &[bool], failures: usize) -> Vec<bool> {
        let (say, hints) = mpsc::channel();
        for word in words {
            say.send(*word).unwrap();
        }
        drop(say);
        let (left, told) = (Cell::new(failures), RefCell::new(Vec::new()));
        tell(&hints, |locked| {
            if left.get() > 0 {
                left.set(left.get() - 1);
                return Err("no");
            }
            told.borrow_mut().push(locked);
            Ok(())
        });
        told.into_inner()
    }

    #[test]
    fn says_it_again_until_it_is_known() {
        assert_eq!(told(&[true, false], 0), [true, false]);
        assert_eq!(told(&[false], 2), [false]);
    }

    #[test]
    fn only_the_last_word_counts() {
        assert_eq!(told(&[true, false], 1), [false]);
    }

    #[test]
    fn gives_up_so_that_the_process_can_end() {
        assert_eq!(told(&[true], usize::MAX), [] as [bool; 0]);
        let start = Instant::now();
        assert_eq!(told(&[false], usize::MAX), [] as [bool; 0]);
        assert!(start.elapsed() < PATIENCE * 3);
    }
}
