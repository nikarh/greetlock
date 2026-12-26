//! What Plymouth's client and its daemon say to each other. Others speak it as well: systemd, dracut, compositors.

/// In the abstract namespace, so it is there before any file system and through every change of the root.
pub const SOCKET: &[u8] = b"/org/freedesktop/plymouthd";

pub const DONE: u8 = 0x06;
pub const REFUSED: u8 = 0x15;
/// Its length follows, and then the answer
pub const ANSWER: u8 = 0x02;
pub const NO_ANSWER: u8 = 0x05;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Ping,
    /// What is happening: boot-up, shutdown, reboot, updates, …
    Mode(String),
    /// How far the updates are, in percent
    Progress(u8),
    Password(String),
    Question(String),
    /// Passwords that were typed before. None are kept
    Cached,
    Message(String),
    HideMessage(String),
    NewRoot(String),
    /// Let go of the screen, but leave the picture on it
    Deactivate,
    Reactivate,
    Show,
    /// Somebody wants the console to be seen
    Hide,
    Quit {
        retain: bool,
    },
    HasTerminal,
    /// Nothing that a boot splash without themes would do anything about
    Ignored(char),
    Unknown(char),
}

/// The first request in there, and how many bytes it has. `None` if some are missing, an error if it can't be one.
pub fn parse(bytes: &[u8]) -> Result<Option<(Request, usize)>, ()> {
    let (command, argument, length) = match bytes {
        [] | [_] | [_, 2] => return Ok(None),
        [command, 0, ..] => (*command, "", 2),
        // The length counts the zero at the end
        [_, 2, 0, ..] => return Err(()),
        [command, 2, length, rest @ ..] => {
            let length = usize::from(*length);
            let Some(argument) = rest.get(..length) else {
                return Ok(None);
            };
            let [argument @ .., 0] = argument else {
                return Err(());
            };
            let argument = std::str::from_utf8(argument).map_err(|_| ())?;
            (*command, argument, 3 + length)
        }
        _ => return Err(()),
    };
    let text = || argument.to_owned();
    let request = match command {
        b'P' => Request::Ping,
        b'C' => Request::Mode(text()),
        b'u' => Request::Progress(argument.parse().map_or(0, |p: u8| p.min(100))),
        b'*' => Request::Password(text()),
        b'W' => Request::Question(text()),
        b'c' => Request::Cached,
        b'M' => Request::Message(text()),
        b'm' => Request::HideMessage(text()),
        b'R' => Request::NewRoot(text()),
        b'D' => Request::Deactivate,
        b'r' => Request::Reactivate,
        b'$' => Request::Show,
        b'H' => Request::Hide,
        b'Q' => Request::Quit {
            retain: !argument.is_empty(),
        },
        b'V' => Request::HasTerminal,
        b'U' | b'S' | b'l' | b'A' | b'a' | b'!' | b'L' => Request::Ignored(command.into()),
        _ => Request::Unknown(command.into()),
    };
    Ok(Some((request, length)))
}

/// `None` if the text is too long for it.
pub fn request(command: char, argument: Option<&str>) -> Option<Vec<u8>> {
    let mut bytes = vec![u8::try_from(command).ok()?];
    match argument {
        None => bytes.push(0),
        Some(argument) => {
            bytes.extend([2, u8::try_from(argument.len() + 1).ok()?]);
            bytes.extend(argument.as_bytes());
            bytes.push(0);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_systemd_sends() {
        // plymouth_send_msg(): a message and a wish about the bar, at once
        let bytes = b"M\x02\x06hello\0A\0";
        let (message, length) = parse(bytes).unwrap().unwrap();
        assert_eq!((message, length), (Request::Message("hello".into()), 9));
        assert_eq!(
            parse(&bytes[length..]),
            Ok(Some((Request::Ignored('A'), 2)))
        );
        for cut in 0..length {
            assert_eq!(parse(&bytes[..cut]), Ok(None), "{cut}");
        }
    }

    #[test]
    fn requests_come_back() {
        for (command, argument, expected) in [
            ('Q', None, Request::Quit { retain: false }),
            ('Q', Some("\u{1}"), Request::Quit { retain: true }),
            (
                '*',
                Some("PIN für ä:"),
                Request::Password("PIN für ä:".into()),
            ),
            ('u', Some("150"), Request::Progress(100)),
            ('u', Some("x"), Request::Progress(0)),
            ('P', None, Request::Ping),
            ('~', None, Request::Unknown('~')),
        ] {
            let bytes = request(command, argument).unwrap();
            assert_eq!(parse(&bytes), Ok(Some((expected, bytes.len()))));
        }
        assert_eq!(request('M', Some(&"x".repeat(255))), None);
        assert!(request('M', Some(&"x".repeat(254))).is_some());
    }

    #[test]
    fn nonsense() {
        assert_eq!(parse(b"M\x02\0"), Err(()));
        assert_eq!(parse(b"M\x02\x03abc"), Err(()));
        assert_eq!(parse(b"M\x02\x02\xff\0"), Err(()));
        assert_eq!(parse(b"GET / HTTP/1.1"), Err(()));
    }
}
