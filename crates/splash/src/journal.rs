//! What systemd's journal says, read by `journalctl`, which every initramfs with systemd has.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::process::{Child, ChildStdout, Command, Stdio};

/// More than a tall display shows.
const LINES: usize = 200;
/// Longer than a wide one.
const LONGEST: usize = 400;

pub struct Journal {
    /// Until it has ended
    child: Option<Child>,
    output: Option<ChildStdout>,
    rest: Vec<u8>,
    lines: VecDeque<String>,
}

const AUDIT: &[u8] = b" kernel: audit: type=";

impl Journal {
    /// All of this boot, and what comes from now on.
    pub fn follow() -> Option<Self> {
        let count = format!("-n{LINES}");
        let mut arguments = vec!["-b", "-f", &count, "-o", "short-monotonic", "--no-hostname"];
        // The audit's lines say again what systemd says, only longer
        arguments.extend([
            "_TRANSPORT=journal",
            "_TRANSPORT=stdout",
            "_TRANSPORT=syslog",
            "_TRANSPORT=kernel",
            "_TRANSPORT=driver",
        ]);
        Self::start(&arguments)
    }

    /// The last words of a unit itself. What systemd says about it is on the screen anyway.
    pub fn of_unit(unit: &str) -> Option<Self> {
        let own = format!("_SYSTEMD_UNIT={unit}");
        Self::start(&["-b", "-n4", "-o", "cat", &own])
    }

    /// Without `journalctl`.
    #[cfg(test)]
    pub fn of_lines(lines: impl Iterator<Item = String>) -> Self {
        Self {
            child: None,
            output: None,
            rest: Vec::new(),
            lines: lines.collect(),
        }
    }

    fn start(arguments: &[&str]) -> Option<Self> {
        let started = Command::new("journalctl")
            // Not what the programs of users say: anybody in front of the machine can read this
            .args(["--no-pager", "-q", "--system"])
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = started
            .inspect_err(|error| tracing::warn!("no journal: {error}"))
            .ok()?;
        let output = child.stdout.take()?;
        rustix::io::ioctl_fionbio(&output, true).ok()?;
        Some(Self {
            child: Some(child),
            output: Some(output),
            rest: Vec::new(),
            lines: VecDeque::new(),
        })
    }

    /// `None` once everything is read.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.output.as_ref().map(AsFd::as_fd)
    }

    /// Whether there is anything new.
    pub fn read(&mut self) -> bool {
        let mut new = false;
        let mut buffer = [0; 8 << 10];
        while let Some(output) = &mut self.output {
            match output.read(&mut buffer) {
                Ok(0) => {
                    self.output = None;
                    self.reap();
                    if !self.rest.is_empty() {
                        self.rest.push(b'\n');
                    }
                }
                Ok(length) => self
                    .rest
                    .extend_from_slice(buffer.get(..length).unwrap_or_default()),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
            while let Some(end) = self.rest.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.rest.drain(..=end).collect();
                // The kernel's copy of what the audit says, see `follow`
                if !line.windows(AUDIT.len()).any(|part| part == AUDIT) {
                    self.lines.push_back(readable(&line));
                    new = true;
                }
            }
        }
        let old = self.lines.len().saturating_sub(LINES);
        self.lines.drain(..old);
        new
    }

    /// Once it has ended, or is about to. If it waits for a disk that takes a while, and the splash doesn't.
    fn reap(&mut self) {
        if let Some(mut child) = self.child.take()
            && matches!(child.try_wait(), Ok(None))
        {
            std::thread::spawn(move || child.wait());
        }
    }

    /// The last ones, the oldest first.
    pub fn last(&self, count: usize) -> impl Iterator<Item = &str> {
        let skipped = self.lines.len().saturating_sub(count);
        self.lines.iter().skip(skipped).map(String::as_str)
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
        }
        self.reap();
    }
}

/// Without colors and other things that a terminal would understand.
fn readable(line: &[u8]) -> String {
    let line = String::from_utf8_lossy(line);
    let mut text = String::new();
    let mut characters = line.trim_end().chars().take(LONGEST);
    while let Some(c) = characters.next() {
        match c {
            '\u{1b}' => {
                // "\e[1;31m" ends with its first letter
                let _ = characters.by_ref().find(char::is_ascii_alphabetic);
            }
            '\t' => text.push_str("    "),
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_go() {
        let line = b"\x1b[0;1;31mFailed\x1b[0m to\tstart \xff\r\n";
        assert_eq!(readable(line), "Failed to    start \u{fffd}");
        assert_eq!(readable(b"\x1b"), "");
    }
}
