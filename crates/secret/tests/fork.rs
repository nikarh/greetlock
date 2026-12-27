//! A child has nothing where the page of a secret is, and whatever it maps next can end up there. Only a process with one
//! thread can fork, so this runs without the test harness.
#![allow(clippy::unwrap_used)]

use greetlock_os::process::{self, Fork};
use greetlock_secret::Secret;
use rustix::process::{WaitOptions, waitpid};

/// Whether `check` holds in a child, if there can be one.
fn in_child(check: impl FnOnce() -> bool) -> Option<bool> {
    match process::fork() {
        Err(_) => None,
        Ok(Fork::Child) => std::process::exit(i32::from(!check())),
        Ok(Fork::Parent(child)) => {
            let (_, status) = waitpid(Some(child), WaitOptions::empty()).unwrap().unwrap();
            Some(status.exit_status() == Some(0))
        }
    }
}

fn main() {
    let mut secret = Secret::new();
    assert_eq!(in_child(|| true), Some(true), "there is nothing in it");
    for unreachable in [false, true] {
        secret.set_unreachable(unreachable);
        assert!(secret.extend(b"hunter2"));
        let own = in_child(|| {
            let other = vec![b'A'; 1 << 18];
            std::hint::black_box(&other);
            !secret.bytes().contains(&b'A')
        });
        assert_ne!(own, Some(false), "a child read something else in it");
        let taken = secret.take();
        assert_eq!(in_child(|| true), None, "it is still there");
        drop(taken);
        assert_eq!(
            in_child(|| true),
            Some(true),
            "there is nothing in it any more"
        );
    }
}
