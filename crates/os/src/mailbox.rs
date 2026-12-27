//! Messages from other threads to the event loop.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc;

use rustix::event::EventfdFlags;

/// Lets other threads send messages to the event loop, and wakes it up.
pub struct Mailbox<T> {
    sender: mpsc::Sender<T>,
    wake: Arc<OwnedFd>,
}

impl<T> Clone for Mailbox<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            wake: self.wake.clone(),
        }
    }
}

impl<T> Mailbox<T> {
    pub fn new() -> io::Result<(Self, Inbox<T>)> {
        let wake = Arc::new(rustix::event::eventfd(
            0,
            EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK,
        )?);
        let (sender, receiver) = mpsc::channel();
        Ok((
            Self {
                sender,
                wake: wake.clone(),
            },
            Inbox { receiver, wake },
        ))
    }

    pub fn send(&self, message: T) {
        // The receiver is only gone when the process ends
        if self.sender.send(message).is_ok() {
            let _ = rustix::io::write(&*self.wake, &1u64.to_ne_bytes());
        }
    }
}

pub struct Inbox<T> {
    receiver: mpsc::Receiver<T>,
    wake: Arc<OwnedFd>,
}

impl<T> Inbox<T> {
    #[must_use]
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    #[must_use]
    pub fn next(&self) -> Option<T> {
        let mut count = [0; 8];
        let _ = rustix::io::read(&*self.wake, &mut count);
        self.receiver.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_wakes_up() {
        let (mailbox, inbox) = Mailbox::new().unwrap();
        assert_eq!(inbox.next(), None);
        let other = mailbox.clone();
        std::thread::spawn(move || (0..3).for_each(|i| other.send(i)))
            .join()
            .unwrap();
        let mut poll = [rustix::event::PollFd::from_borrowed_fd(
            inbox.fd(),
            rustix::event::PollFlags::IN,
        )];
        assert_eq!(rustix::event::poll(&mut poll, None).unwrap(), 1);
        assert_eq!(
            std::iter::from_fn(|| inbox.next()).collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }
}
