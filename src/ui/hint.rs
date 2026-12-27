//! Telling logind whether the session is locked. The login screen and others go by it, so it is told again if that fails.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const PAUSE: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(5);
/// The process has to end after unlocking, so that there can be another lock screen
const PATIENCE: Duration = Duration::from_secs(3);

/// Says the last of the `words` until that works. Returns once nobody can say another one, and the last one is told.
pub fn tell<E: std::fmt::Display>(words: &Receiver<bool>, set: impl Fn(bool) -> Result<(), E>) {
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
    use std::sync::mpsc;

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
