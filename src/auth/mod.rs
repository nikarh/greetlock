//! Checking who is there: PAM on the lock screen, greetd (and its PAM) on the login screen, the fingerprint reader.

pub mod fingerprint;
pub mod greetd;
pub mod pam;

/// What PAM or greetd says while it checks an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// It needs another answer, such as a one-time code
    Prompt(String),
    Info(String),
    Error(String),
    Success,
    /// The password was right, and a session the user already had is shown instead of a new one
    Switched,
    Failure(String),
}

impl Event {
    /// For the socket to the process PAM runs in.
    fn encode(&self) -> Vec<u8> {
        let (tag, text) = match self {
            Self::Prompt(text) => (b'P', text.as_str()),
            Self::Info(text) => (b'I', text.as_str()),
            Self::Error(text) => (b'E', text.as_str()),
            Self::Success => (b'S', ""),
            // Only greetd's side says it, which doesn't use this
            Self::Switched => (b'W', ""),
            Self::Failure(text) => (b'F', text.as_str()),
        };
        std::iter::once(tag)
            .chain(text.bytes().take(MAX_MESSAGE - 1))
            .collect()
    }

    fn decode(message: &[u8]) -> Option<Self> {
        let (tag, text) = message.split_first()?;
        let text = String::from_utf8_lossy(text).into_owned();
        Some(match tag {
            b'P' => Self::Prompt(text),
            b'I' => Self::Info(text),
            b'E' => Self::Error(text),
            // Exactly this, nothing that merely starts like it
            b'S' if message.len() == 1 => Self::Success,
            b'F' => Self::Failure(text),
            _ => return None,
        })
    }
}

const MAX_MESSAGE: usize = 1024;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_survive_the_socket() {
        for event in [
            Event::Prompt("Code:".into()),
            Event::Info("ü".into()),
            Event::Error(String::new()),
            Event::Success,
            Event::Failure("no".into()),
        ] {
            assert_eq!(Event::decode(&event.encode()), Some(event));
        }
        let long = Event::Info("x".repeat(5000)).encode();
        assert_eq!(long.len(), MAX_MESSAGE);
        for wrong in [&b""[..], b"X", b"S ", b"\0"] {
            assert_eq!(Event::decode(wrong), None);
        }
    }
}
