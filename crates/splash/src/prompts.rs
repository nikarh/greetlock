//! Who asks for a password, see <https://systemd.io/PASSWORD_AGENTS/>.

use std::io::{self, IoSlice};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::time::Duration;

use greetlock_os::files;
use greetlock_secret::Secret;
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::net::{SendAncillaryBuffer, SendFlags};
use rustix::process::{Pid, PidfdFlags};
use rustix::time::ClockId;

pub const DIRECTORY: &str = "/run/systemd/ask-password";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Never used again
    pub id: String,
    pub from: From,
    pub pid: Option<i32>,
    pub message: String,
    /// Whether what is typed may be shown
    pub echo: bool,
    /// Whether not even the number of characters may be shown
    pub silent: bool,
    /// On the monotonic clock
    until: Option<Duration>,
}

/// Where the answer goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum From {
    Socket(PathBuf),
    /// Of Plymouth's protocol
    Client(u64),
}

impl Prompt {
    /// Of a client of the protocol, its `count`th.
    pub fn of_client(client: u64, count: usize, pid: Option<i32>, message: &str) -> Self {
        Self {
            id: format!("client {client}, {count}"),
            from: From::Client(client),
            pid,
            message: message.into(),
            echo: false,
            silent: false,
            until: None,
        }
    }

    fn parse(file: &str, text: &str) -> Option<Self> {
        let mut socket = None;
        let mut prompt = Self {
            id: file.into(),
            from: From::Client(0),
            pid: None,
            message: String::new(),
            echo: false,
            silent: false,
            until: None,
        };
        let mut inside = false;
        for line in text.lines() {
            if line.starts_with('[') {
                inside = line.trim() == "[Ask]";
            }
            let Some((key, value)) = line.split_once('=').filter(|_| inside) else {
                continue;
            };
            match key {
                "PID" => prompt.pid = value.parse().ok().filter(|pid| *pid > 0),
                "Socket" => socket = Some(PathBuf::from(value)),
                "Message" => prompt.message = value.into(),
                "Echo" => prompt.echo = value == "1",
                "Silent" => prompt.silent = value == "1",
                "NotAfter" => {
                    prompt.until = value
                        .parse()
                        .ok()
                        .filter(|until| *until > 0)
                        .map(Duration::from_micros);
                }
                _ => {}
            }
        }
        prompt.from = From::Socket(socket.filter(|path| path.is_absolute())?);
        Some(prompt)
    }

    /// How long it still waits, if not for ever.
    pub fn left(&self) -> Option<Duration> {
        let now = rustix::time::clock_gettime(ClockId::Monotonic);
        let now = Duration::try_from(now).unwrap_or_default();
        self.until.map(|until| until.saturating_sub(now))
    }

    fn is_waiting(&self) -> bool {
        let pid = self.pid.and_then(Pid::from_raw);
        let lives = pid.is_none_or(|pid| rustix::process::test_kill_process(pid).is_ok());
        lives && self.left() != Some(Duration::ZERO)
    }

    /// Becomes readable when who asks is gone.
    pub fn process(&self) -> Option<OwnedFd> {
        let pid = Pid::from_raw(self.pid?)?;
        rustix::process::pidfd_open(pid, PidfdFlags::empty()).ok()
    }
}

/// Hands over what was typed. Goes from its page straight into the kernel.
pub fn send(to: &Path, secret: &Secret) -> io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    socket.connect(to)?;
    rustix::net::sendmsg(
        &socket,
        &[IoSlice::new(b"+"), IoSlice::new(secret.bytes())],
        &mut SendAncillaryBuffer::default(),
        SendFlags::NOSIGNAL,
    )?;
    Ok(())
}

/// The directory with the questions.
pub struct Prompts {
    directory: PathBuf,
    watch: OwnedFd,
}

impl Prompts {
    pub fn watch(directory: &Path) -> io::Result<Self> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(directory)?;
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let what = WatchFlags::CLOSE_WRITE
            | WatchFlags::MOVED_TO
            | WatchFlags::MOVED_FROM
            | WatchFlags::DELETE
            | WatchFlags::ONLYDIR;
        inotify::add_watch(&watch, directory, what)?;
        Ok(Self {
            directory: directory.into(),
            watch,
        })
    }

    /// All that wait for an answer now, the oldest first.
    pub fn read(&self) -> Vec<Prompt> {
        // What changed doesn't matter, as all of them are read again
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut changes = inotify::Reader::new(&self.watch, &mut buffer);
        while changes.next().is_ok() {}

        if !self.directory.metadata().is_ok_and(|d| files::is_own(&d)) {
            tracing::warn!("{} belongs to somebody else", self.directory.display());
            return Vec::new();
        }
        let Ok(directory) = std::fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut prompts: Vec<_> = directory
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name().into_string().ok()?;
                if !name.starts_with("ask.") {
                    return None;
                }
                let metadata = entry.metadata().ok()?;
                if !metadata.is_file() || !files::is_own(&metadata) {
                    return None;
                }
                let text = std::fs::read(entry.path()).ok()?;
                let prompt = Prompt::parse(&name, &String::from_utf8_lossy(&text))?;
                let age = (metadata.mtime(), metadata.mtime_nsec());
                prompt.is_waiting().then_some((age, prompt))
            })
            .collect();
        prompts.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.id.cmp(&y.id)));
        prompts.into_iter().map(|(_, prompt)| prompt).collect()
    }
}

impl AsFd for Prompts {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.watch.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASK: &str = "[Ask]\nPID=1\nSocket=/run/systemd/ask-password/sck.1234\nAcceptCached=1\nEcho=0\n\
        NotAfter=0\nSilent=0\nMessage=Please enter passphrase for disk Größe=1 (root):\nIcon=drive-harddisk\n\
        Id=cryptsetup:/dev/vdb\n";

    #[test]
    fn parses_what_systemd_writes() {
        let prompt = Prompt::parse("ask.x", ASK).unwrap();
        assert_eq!(
            prompt.message,
            "Please enter passphrase for disk Größe=1 (root):"
        );
        assert_eq!(
            (prompt.pid, prompt.echo, prompt.silent),
            (Some(1), false, false)
        );
        assert_eq!(prompt.left(), None);
        let late = Prompt::parse("ask.x", &ASK.replace("NotAfter=0", "NotAfter=1")).unwrap();
        assert_eq!(late.left(), Some(Duration::ZERO));
        assert_eq!(Prompt::parse("ask.x", "Socket=/x\n"), None);
        assert_eq!(Prompt::parse("ask.x", "[Ask]\nSocket=x\n"), None);
        assert_eq!(Prompt::parse("ask.x", ""), None);
    }

    #[test]
    fn asks_and_answers() {
        let directory = std::env::temp_dir().join(format!("greetlock-ask-{}", std::process::id()));
        let prompts = Prompts::watch(&directory).unwrap();
        assert_eq!(prompts.read(), []);

        let path = directory.join("sck.1");
        let socket = UnixDatagram::bind(&path).unwrap();
        let me = std::process::id();
        let text = ASK
            .replace("/run/systemd/ask-password/sck.1234", path.to_str().unwrap())
            .replace("PID=1\n", &format!("PID={me}\n"));
        std::fs::write(directory.join("ask.1"), &text).unwrap();
        std::fs::write(directory.join("tmp.2"), &text).unwrap();
        // Whoever asked this isn't there any more
        let dead = text.replace(&format!("PID={me}\n"), "PID=2147483647\n");
        std::fs::write(directory.join("ask.3"), dead).unwrap();

        let found = prompts.read();
        let [prompt] = found.as_slice() else {
            panic!("{found:?}")
        };
        let mut secret = Secret::new();
        assert!("pass wörd".chars().all(|c| secret.push(c)));
        assert_eq!(prompt.from, From::Socket(path.clone()));
        send(&path, &secret).unwrap();
        send(&path, &Secret::new()).unwrap();
        let mut buffer = [0; 64];
        let length = socket.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], "+pass wörd".as_bytes());
        assert_eq!(socket.recv(&mut buffer).unwrap(), 1);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
