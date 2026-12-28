//! PAM, in processes of its own.
//!
//! Its modules run arbitrary code, may block for seconds and may crash. There they can't stop the lock screen from
//! drawing, nor see its memory. The first of these processes is forked before there are any threads. It runs no modules
//! and never sees a password: it forks another one for each conversation with PAM, and kills it when nobody wants it any
//! more. The lock screen talks to that one over a socket pair, one message per answer.
//!
//! A conversation can begin before there is an answer (`StartCheck`). One that nobody has answered only ever ends by
//! being killed. If PAM got to know that there is no answer, its modules would take that for a wrong one: `pam_unix`
//! fails then, and `pam_faillock` counts it.

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::time::Duration;

use greetlock_os::process::{self, Fork};
use greetlock_pam::Conversation;
use greetlock_scene::config::StartCheck;
use greetlock_secret::Secret;
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
};
use rustix::process::{PidfdFlags, Signal, WaitOptions};
use rustix::time::ClockId;

use super::{Event, MAX_MESSAGE};

/// How old a conversation may be when it gets its first answer. After that another one begins, which costs as much as if
/// none had been there. So nothing has to wake up for this: it is enough to look when somebody types.
///
/// Modules look at the world when they begin (how often a password was wrong, whether a server answers), and some wait
/// only for so long. They are used to people who take their time at a prompt, but not to more than `login` gives them,
/// which is this long (`LOGIN_TIMEOUT`).
const FRESH: Duration = Duration::from_secs(60);
/// For one that was killed. Longer only if the kernel can't end it, as it waits for a disk
const LAST_BREATH: Timespec = Timespec {
    tv_sec: 1,
    tv_nsec: 0,
};

/// The orders for the first process. Those to begin come with the socket for the conversation.
const BEGIN: u8 = b'B';
/// The same, and there is no answer yet
const BEGIN_EARLY: u8 = b'E';
const END: u8 = b'X';

/// The end of the lock screen.
pub struct Pam {
    orders: OwnedFd,
    when: StartCheck,
    check: Option<Check>,
    /// Something is in the field
    typed: bool,
}

/// One conversation.
struct Check {
    /// None: its process has nothing more to say
    socket: Option<OwnedFd>,
    /// By the clock that goes on while the machine sleeps
    since: Duration,
    state: State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Nobody has answered yet
    Waiting { asked: bool },
    /// PAM is content without an answer. Waits for Enter
    Approved,
    /// PAM isn't, before it asked anything. Its process begins again with an answer
    Refused,
    /// It ended in another way
    Gone,
    Answered {
        /// PAM hasn't asked for this answer yet
        unread: bool,
        /// It began before there was one, so it begins again if it fails without having asked
        again: bool,
    },
}

impl Check {
    fn is_answered(&self) -> bool {
        matches!(self.state, State::Answered { .. })
    }

    fn is_fresh(&self) -> bool {
        now().saturating_sub(self.since) < FRESH
    }
}

fn now() -> Duration {
    let now = rustix::time::clock_gettime(ClockId::Boottime);
    Duration::try_from(now).unwrap_or_default()
}

/// What became of an answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    Checking,
    /// It isn't needed: PAM was content before
    Approved,
}

impl Pam {
    /// Forks, so there must be no other threads yet.
    pub fn start(service: &str, user: &str, when: StartCheck) -> io::Result<Self> {
        let service = usable_service(service);
        let (ours, theirs) = pair()?;
        match process::fork()? {
            Fork::Parent(_) => Ok(Self::with(ours, when)),
            Fork::Child => {
                process::die_with_parent();
                drop(ours);
                take_orders(&theirs, service, user);
                std::process::exit(0);
            }
        }
    }

    fn with(orders: OwnedFd, when: StartCheck) -> Self {
        Self {
            orders,
            when,
            check: None,
            typed: false,
        }
    }

    /// Only readable once the process is gone, and without it nobody gets in any more.
    pub fn process(&self) -> BorrowedFd<'_> {
        self.orders.as_fd()
    }

    /// Readable when there may be an `event`.
    pub fn conversation(&self) -> Option<BorrowedFd<'_>> {
        self.check.as_ref()?.socket.as_ref().map(AsFd::as_fd)
    }

    /// Somebody could type a password now: the screen is locked, or the last check is over.
    pub fn ready(&mut self) {
        if self.when == StartCheck::Lock && self.check.is_none() {
            self.begin_early();
        }
    }

    /// After each change of the field. Returns whether what PAM said is of no interest any more.
    pub fn typed(&mut self, typed: bool) -> bool {
        self.typed = typed;
        if self.when == StartCheck::Enter || self.check.as_ref().is_some_and(Check::is_answered) {
            return false;
        }
        let approved = |check: &Check| check.state == State::Approved;
        if !typed && (self.when == StartCheck::Key || self.check.as_ref().is_some_and(approved)) {
            let ended = self.leave();
            self.ready();
            return ended;
        }
        if self.check.as_ref().is_some_and(Check::is_fresh) {
            return false;
        }
        self.begin_early();
        true
    }

    /// Nobody will answer: ends the conversation, unless it has an answer already. Returns whether there was one.
    pub fn leave(&mut self) -> bool {
        if self.check.take_if(|check| !check.is_answered()).is_none() {
            return false;
        }
        let end = rustix::net::send(&self.orders, &[END], SendFlags::NOSIGNAL);
        if let Err(error) = end {
            tracing::warn!("can't end the conversation with PAM: {error}");
        }
        true
    }

    /// Starts checking, or answers what PAM asked.
    pub fn answer(&mut self, secret: &Secret) -> io::Result<Answered> {
        if let Some(check) = &mut self.check
            && (check.is_answered() || check.is_fresh())
        {
            if check.state == State::Approved {
                self.leave();
                return Ok(Answered::Approved);
            }
            let sent = check.socket.as_ref().map(|to| send_secret(to, secret));
            // Otherwise it ended a moment ago, and somebody else has to be asked
            if matches!(sent, Some(Ok(()))) {
                let asked = !matches!(
                    check.state,
                    State::Waiting { asked: false } | State::Refused
                );
                check.state = State::Answered {
                    unread: !asked,
                    again: check.state == State::Waiting { asked: false },
                };
                return Ok(Answered::Checking);
            }
        }
        self.begin(BEGIN)?;
        let check = self.check.as_mut();
        let check = check.ok_or_else(|| io::Error::other("no conversation"))?;
        check.state = State::Answered {
            unread: true,
            again: false,
        };
        let sent = check.socket.as_ref().map(|to| send_secret(to, secret));
        match sent {
            Some(Err(error)) if error.kind() != io::ErrorKind::BrokenPipe => {
                self.check = None;
                Err(error)
            }
            // Or it is over already, and says how
            _ => Ok(Answered::Checking),
        }
    }

    /// What PAM says next, if somebody has to know. Call it when `conversation` is readable.
    pub fn event(&mut self) -> Option<Event> {
        let check = self.check.as_mut()?;
        let mut buffer = [0; MAX_MESSAGE];
        let socket = check.socket.as_ref()?;
        let received = loop {
            match rustix::net::recv(socket, &mut buffer, RecvFlags::DONTWAIT) {
                // It ended without reading the answer. Said once, and what it told us before that is still there
                Err(Errno::CONNRESET) => {}
                received => break received,
            }
        };
        let event = match received {
            Err(Errno::AGAIN | Errno::INTR) => return None,
            Ok((len, _)) => Event::decode(buffer.get(..len).unwrap_or_default()),
            Err(_) => None,
        };
        let Some(event) = event else {
            check.socket = None;
            tracing::warn!("a module of PAM ended its process");
            if check.is_answered() {
                self.check = None;
                return Some(Event::Failure("Can't check the password".into()));
            }
            check.state = State::Gone;
            return None;
        };
        match (check.state, event) {
            // What was typed, or will be, is the answer to the first question, whatever that is
            (State::Waiting { .. }, Event::Prompt(_)) => {
                check.state = State::Waiting { asked: true };
                None
            }
            // Somebody is typing, and the rest of it would go to the desktop
            (State::Waiting { .. }, Event::Success) if self.typed => {
                (check.state, check.socket) = (State::Approved, None);
                Some(Event::Info("Press Enter to unlock".into()))
            }
            (State::Waiting { .. }, Event::Failure(error)) => {
                tracing::debug!("PAM didn't ask for a password: {error}");
                check.state = State::Refused;
                None
            }
            (
                State::Answered {
                    unread: true,
                    again,
                },
                Event::Prompt(_),
            ) => {
                check.state = State::Answered {
                    unread: false,
                    again,
                };
                None
            }
            (
                State::Answered {
                    unread: true,
                    again: true,
                },
                Event::Failure(_),
            ) => {
                check.state = State::Answered {
                    unread: true,
                    again: false,
                };
                None
            }
            (_, event) => {
                if matches!(event, Event::Success | Event::Failure(_)) {
                    self.check = None;
                }
                Some(event)
            }
        }
    }

    fn begin_early(&mut self) {
        if let Err(error) = self.begin(BEGIN_EARLY) {
            tracing::warn!("can't start checking before there is a password: {error}");
        }
    }

    /// The one before ends, if there is one.
    fn begin(&mut self, order: u8) -> io::Result<()> {
        self.check = None;
        let (ours, theirs) = pair()?;
        let fds = [theirs.as_fd()];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut with = SendAncillaryBuffer::new(&mut space);
        with.push(SendAncillaryMessage::ScmRights(&fds));
        rustix::net::sendmsg(
            &self.orders,
            &[IoSlice::new(&[order])],
            &mut with,
            SendFlags::NOSIGNAL,
        )?;
        let early = order == BEGIN_EARLY;
        tracing::debug!(
            "PAM starts, {} an answer",
            if early { "before" } else { "with" }
        );
        self.check = Some(Check {
            socket: Some(ours),
            since: now(),
            state: State::Waiting { asked: false },
        });
        Ok(())
    }
}

fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    Ok(rustix::net::socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )?)
}

/// Without a file for the service PAM uses `other`, which lets nobody in: the user would be locked out.
fn usable_service(service: &str) -> &str {
    let exists = |name: &str| {
        !name.contains('/')
            && ["/etc/pam.d", "/usr/lib/pam.d"]
                .iter()
                .any(|dir| Path::new(dir).join(name).exists())
    };
    if exists(service) {
        return service;
    }
    tracing::warn!("no PAM service {service:?}, using login");
    "login"
}

/// Never empty, an empty message would look like the end.
fn send_secret(socket: &OwnedFd, secret: &Secret) -> io::Result<()> {
    let mut message = Secret::new();
    if !(message.extend(b"A") && message.extend(secret.bytes())) {
        return Err(io::ErrorKind::OutOfMemory.into());
    }
    rustix::net::send(socket, message.bytes(), SendFlags::NOSIGNAL)?;
    Ok(())
}

fn receive_secret(socket: &OwnedFd) -> Option<Secret> {
    let mut buffer = [0; Secret::MAX_TYPED + 1];
    let received = loop {
        match rustix::net::recv(socket, &mut buffer, RecvFlags::empty()) {
            Err(Errno::INTR) => {}
            result => break result,
        }
    };
    let mut secret = Secret::new();
    let complete = match received {
        Ok((len, _)) if len > 0 => secret.extend(buffer.get(1..len)?),
        _ => false,
    };
    zeroize::Zeroize::zeroize(&mut buffer[..]);
    complete.then_some(secret)
}

/// The first process: begins and ends conversations until the lock screen is gone.
fn take_orders(orders: &OwnedFd, service: &str, user: &str) {
    let mut running: Option<OwnedFd> = None;
    loop {
        let mut polls = vec![PollFd::new(orders, PollFlags::IN)];
        // Says so when it ends
        if let Some(conversation) = &running {
            polls.push(PollFd::new(conversation, PollFlags::IN));
        }
        if let Err(error) = rustix::event::poll(&mut polls, None)
            && error != Errno::INTR
        {
            tracing::error!("can't wait for the lock screen: {error}");
            return;
        }
        let ordered = polls.first().is_some_and(|p| !p.revents().is_empty());
        let over = polls.get(1).is_some_and(|p| !p.revents().is_empty());
        if over {
            running = None;
        }
        if ordered {
            let order = receive_order(orders);
            if let Some(conversation) = running.take() {
                end(&conversation);
            }
            match order {
                None => return,
                Some((order, Some(socket))) => match process::fork() {
                    Ok(Fork::Child) => {
                        process::die_with_parent();
                        let check =
                            |talk: &mut Talk| greetlock_pam::authenticate(service, user, talk);
                        converse(&socket, order == BEGIN_EARLY, process::end_now, check);
                        process::end_now();
                    }
                    Ok(Fork::Parent(pid)) => {
                        match rustix::process::pidfd_open(pid, PidfdFlags::empty()) {
                            Ok(conversation) => running = Some(conversation),
                            // It ends when the lock screen lets go of it
                            Err(error) => tracing::warn!("can't watch PAM: {error}"),
                        }
                    }
                    // The socket is closed, which says so
                    Err(error) => tracing::error!("can't start PAM: {error}"),
                },
                Some((_, None)) => {}
            }
        }
        while let Ok(Some(_)) = rustix::process::wait(WaitOptions::NOHANG) {}
    }
}

/// None: there is nobody left to give any.
fn receive_order(orders: &OwnedFd) -> Option<(u8, Option<OwnedFd>)> {
    let mut order = [0];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut with = RecvAncillaryBuffer::new(&mut space);
    let received = rustix::net::recvmsg(
        orders,
        &mut [IoSliceMut::new(&mut order)],
        &mut with,
        RecvFlags::CMSG_CLOEXEC,
    );
    if !received.is_ok_and(|message| message.bytes == 1) {
        return None;
    }
    let mut sockets = with.drain().filter_map(|message| match message {
        RecvAncillaryMessage::ScmRights(mut sockets) => sockets.next(),
        _ => None,
    });
    Some((order[0], sockets.next()))
}

/// It may hold a device that the next one wants, so it has to be gone first.
fn end(conversation: &OwnedFd) {
    let _ = rustix::process::pidfd_send_signal(conversation, Signal::KILL);
    let mut polls = [PollFd::new(conversation, PollFlags::IN)];
    let _ = rustix::event::poll(&mut polls, Some(&LAST_BREATH));
}

/// The end of a conversation's process.
struct Talk<'a> {
    socket: &'a OwnedFd,
    /// What was typed before PAM asked. Answers its first question
    typed: Option<Secret>,
    answered: bool,
    end: fn() -> !,
}

impl Talk<'_> {
    fn say(&self, event: &Event) {
        if rustix::net::send(self.socket, &event.encode(), SendFlags::NOSIGNAL).is_err() {
            (self.end)();
        }
    }

    /// PAM never hears that there is none.
    fn receive(&self) -> Secret {
        receive_secret(self.socket).unwrap_or_else(|| (self.end)())
    }
}

impl Conversation for Talk<'_> {
    fn ask(&mut self, question: String) -> Option<Secret> {
        self.say(&Event::Prompt(question));
        let answer = self.typed.take().unwrap_or_else(|| self.receive());
        self.answered = true;
        Some(answer)
    }

    fn info(&mut self, text: String) {
        self.say(&Event::Info(text));
    }

    fn error(&mut self, text: String) {
        self.say(&Event::Error(text));
    }
}

/// Once. Or twice, if it began `early` and failed before it asked for anything: then the first answer deserves a try of
/// its own.
fn converse(
    socket: &OwnedFd,
    mut early: bool,
    end: fn() -> !,
    mut check: impl FnMut(&mut Talk) -> Result<(), String>,
) {
    let mut talk = Talk {
        socket,
        typed: None,
        answered: false,
        end,
    };
    loop {
        let result = check(&mut talk);
        let again = early && result.is_err() && !talk.answered;
        talk.say(&result.map_or_else(Event::Failure, |()| Event::Success));
        if !again {
            return;
        }
        early = false;
        talk.typed = Some(talk.receive());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::thread::JoinHandle;

    use super::*;

    /// What a list of modules does in one conversation.
    type Modules = fn(&mut Talk) -> Result<(), String>;

    /// Stands in for the first process. The conversations are threads here, which nobody can kill: what would end their
    /// process is a panic.
    struct Fake {
        pam: Pam,
        orders: Receiver<char>,
        conversations: Receiver<JoinHandle<()>>,
    }

    fn fake(when: StartCheck, modules: Modules) -> Fake {
        let (ours, theirs) = pair().unwrap();
        let (say, orders) = channel();
        let (begun, conversations) = channel();
        std::thread::spawn(move || {
            while let Some((order, socket)) = receive_order(&theirs) {
                say.send(char::from(order)).unwrap();
                let Some(socket) = socket else { continue };
                let end = || panic!("the end of the process");
                let early = order == BEGIN_EARLY;
                let one = std::thread::spawn(move || converse(&socket, early, end, modules));
                begun.send(one).unwrap();
            }
        });
        Fake {
            pam: Pam::with(ours, when),
            orders,
            conversations,
        }
    }

    impl Fake {
        /// All orders so far.
        fn orders(&self) -> String {
            let next = || self.orders.recv_timeout(Duration::from_millis(100)).ok();
            std::iter::from_fn(next).collect()
        }

        /// What the lock screen hears within so many messages.
        fn hears(&mut self, messages: usize) -> Vec<Event> {
            let mut heard = Vec::new();
            for _ in 0..messages {
                let socket = self.pam.conversation().expect("a conversation");
                let mut polls = [PollFd::from_borrowed_fd(socket, PollFlags::IN)];
                let long = Timespec {
                    tv_sec: 5,
                    tv_nsec: 0,
                };
                assert_eq!(rustix::event::poll(&mut polls, Some(&long)), Ok(1));
                heard.extend(self.pam.event());
            }
            heard
        }

        fn answers(&mut self, text: &str) -> Answered {
            let mut secret = Secret::new();
            assert!(secret.extend(text.as_bytes()));
            self.pam.answer(&secret).unwrap()
        }

        fn gets_old(&mut self) {
            self.pam.check.as_mut().unwrap().since = Duration::ZERO;
        }
    }

    fn is(talk: &mut Talk, question: &str, right: &str) -> bool {
        let answer = talk
            .ask(question.into())
            .expect("PAM was told that nobody answers");
        answer.bytes() == right.as_bytes()
    }

    fn password(talk: &mut Talk) -> Result<(), String> {
        let right = is(talk, "Password:", "right");
        right.then_some(()).ok_or_else(|| "wrong".into())
    }

    fn password_and_code(talk: &mut Talk) -> Result<(), String> {
        talk.info("Hello".into());
        password(talk)?;
        talk.info("A code was sent".into());
        let right = is(talk, "Code:", "123");
        right.then_some(()).ok_or_else(|| "wrong code".into())
    }

    fn a_finger(talk: &mut Talk) -> Result<(), String> {
        let finger = !talk.answered;
        finger.then_some(()).ok_or_else(|| "no finger".into())
    }

    /// As if whatever was wrong before is over once there is an answer.
    fn not_without_an_answer(talk: &mut Talk) -> Result<(), String> {
        if talk.typed.is_none() {
            return Err("the account is locked".into());
        }
        password(talk)
    }

    #[test]
    fn begins_when_the_config_says() {
        let mut enter = fake(StartCheck::Enter, password);
        enter.pam.ready();
        assert!(!enter.pam.typed(true));
        assert_eq!(enter.orders(), "");
        enter.answers("right");
        assert_eq!(enter.orders(), "B");

        let mut key = fake(StartCheck::Key, password);
        key.pam.ready();
        assert_eq!(key.orders(), "");
        key.pam.typed(true);
        key.pam.typed(true);
        assert_eq!(key.orders(), "E");
        // Everything was deleted
        assert!(key.pam.typed(false));
        assert_eq!(key.orders(), "X");
        assert!(!key.pam.typed(false));
        key.pam.typed(true);
        assert_eq!(key.orders(), "E");

        let mut lock = fake(StartCheck::Lock, password);
        lock.pam.ready();
        lock.pam.ready();
        lock.pam.typed(true);
        lock.pam.typed(false);
        assert_eq!(lock.orders(), "E");
        // Somebody else is selected, and then the own user again
        assert!(lock.pam.leave());
        lock.pam.ready();
        assert_eq!(lock.orders(), "XE");
    }

    #[test]
    fn an_answer_ends_the_same_way_whenever_it_began() {
        for when in [StartCheck::Enter, StartCheck::Key, StartCheck::Lock] {
            for (answer, result) in [
                ("right", Event::Success),
                ("wrong", Event::Failure("wrong".into())),
            ] {
                let mut fake = fake(when, password);
                fake.pam.ready();
                fake.pam.typed(true);
                assert_eq!(fake.answers(answer), Answered::Checking);
                assert!(!fake.pam.leave(), "{when:?}: ended while it was checked");
                // The question isn't for anybody
                assert_eq!(fake.hears(2), [result], "{when:?}");
                assert!(fake.pam.conversation().is_none());
                assert_eq!(fake.orders().len(), 1, "{when:?}");
            }
        }
    }

    #[test]
    fn more_questions_are_asked() {
        for when in [StartCheck::Enter, StartCheck::Key, StartCheck::Lock] {
            let mut fake = fake(when, password_and_code);
            fake.pam.ready();
            fake.pam.typed(true);
            fake.answers("right");
            let heard = fake.hears(4);
            let [hello, sent, code] = ["Hello", "A code was sent", "Code:"].map(String::from);
            let (hello, sent) = (Event::Info(hello), Event::Info(sent));
            assert_eq!(heard, [hello, sent, Event::Prompt(code)], "{when:?}");
            // Nothing typed or deleted meanwhile begins another one, however long it takes
            fake.gets_old();
            assert!(!fake.pam.typed(true) && !fake.pam.typed(false) && !fake.pam.leave());
            fake.answers("123");
            assert_eq!(fake.hears(1), [Event::Success], "{when:?}");
            assert_eq!(fake.orders().len(), 1, "{when:?}");
        }
    }

    #[test]
    fn an_old_one_begins_again() {
        let mut lock = fake(StartCheck::Lock, password);
        lock.pam.ready();
        assert_eq!(lock.hears(1), []);
        lock.gets_old();
        // Nobody is there, so nothing happens
        lock.pam.ready();
        assert_eq!(lock.orders(), "E");
        assert!(lock.pam.typed(true));
        assert_eq!(lock.orders(), "E");
        // Typed slowly
        lock.gets_old();
        lock.answers("right");
        assert_eq!(lock.orders(), "B");
        assert_eq!(lock.hears(2), [Event::Success]);
    }

    #[test]
    fn content_without_an_answer() {
        // Nobody types: that is what this value is for
        let mut lock = fake(StartCheck::Lock, a_finger);
        lock.pam.ready();
        assert_eq!(lock.hears(1), [Event::Success]);

        // Somebody types. The rest of it must not go to the desktop
        for when in [StartCheck::Key, StartCheck::Lock] {
            let waits = [Event::Info("Press Enter to unlock".into())];
            let mut fake = fake(when, a_finger);
            fake.pam.typed(true);
            assert_eq!(fake.hears(1), waits, "{when:?}");
            assert!(fake.pam.conversation().is_none());
            assert_eq!(fake.answers("whatever"), Answered::Approved);
            fake.pam.typed(true);
            assert_eq!(fake.hears(1), waits, "{when:?}");
            // Whoever comes later has to show who they are
            fake.gets_old();
            assert_eq!(fake.answers("whatever"), Answered::Checking);
        }

        // Deleted: it was for somebody who has left
        let mut key = fake(StartCheck::Key, a_finger);
        key.pam.typed(true);
        key.hears(1);
        assert!(key.pam.typed(false));
        assert!(key.pam.check.is_none());
    }

    #[test]
    fn a_failure_before_the_answer_is_not_the_one_of_the_answer() {
        for heard_before in [true, false] {
            let mut key = fake(StartCheck::Key, not_without_an_answer);
            key.pam.typed(true);
            if heard_before {
                assert_eq!(key.hears(1), []);
                // Not again with each key
                key.pam.typed(true);
            } else {
                std::thread::sleep(Duration::from_millis(50));
            }
            key.answers("right");
            let messages = if heard_before { 2 } else { 3 };
            assert_eq!(key.hears(messages), [Event::Success]);
            assert_eq!(key.orders(), "E");
        }
        // Nobody read the answer, and the result gets here all the same
        let mut enter = fake(StartCheck::Enter, a_finger);
        enter.answers("whatever");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(enter.hears(1), [Event::Success]);
        // With an answer there is only one try
        let mut enter = fake(StartCheck::Enter, |_| Err("no".into()));
        enter.answers("right");
        assert_eq!(enter.hears(1), [Event::Failure("no".into())]);
        assert!(enter.conversations.recv().unwrap().join().is_ok());
    }

    #[test]
    fn pam_never_hears_that_nobody_answers() {
        let mut lock = fake(StartCheck::Lock, password);
        lock.pam.ready();
        lock.hears(1);
        lock.pam.leave();
        let conversation = lock.conversations.recv().unwrap();
        let why = conversation.join().unwrap_err();
        assert_eq!(*why.downcast::<&str>().unwrap(), "the end of the process");
    }

    #[test]
    fn a_module_that_crashes() {
        // Before anybody answered nobody has to know, and the answer gets another one
        let mut key = fake(StartCheck::Key, |talk| {
            assert!(talk.typed.is_some(), "crash");
            password(talk)
        });
        key.pam.typed(true);
        assert_eq!(key.hears(1), []);
        assert!(key.pam.conversation().is_none());
        key.answers("right");
        assert_eq!(key.orders(), "EB");

        let mut enter = fake(StartCheck::Enter, |_| panic!("crash"));
        enter.answers("right");
        assert!(matches!(enter.hears(1)[..], [Event::Failure(_)]));
        assert!(enter.pam.conversation().is_none());
    }
}
