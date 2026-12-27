//! The `plymouth` command: the same binary by that name, with the options that others use of Plymouth's.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use greetlock_os::process;
use greetlock_secret::Secret;
use zeroize::Zeroize;

use crate::protocol::{self, ANSWER, DONE};

pub const HELP: &str = "\
Talks to the boot splash of greetlock, as Plymouth's command does to Plymouth

Usage: plymouth COMMAND [OPTIONS]

  --ping                    Whether it is there
  --wait                    Until it is over
  quit [--retain-splash]    End it, and leave its last picture on the screen
  deactivate, reactivate    Let somebody else draw, and draw again
  change-mode --boot-up | --shutdown | --reboot | --updates | --system-upgrade
              | --firmware-upgrade | --system-reset
  system-update --progress=PERCENT
  display-message --text=TEXT
  hide-message --text=TEXT
  ask-for-password [--prompt=TEXT] [--command=COMMAND [--number-of-tries=N]]
  ask-question [--prompt=TEXT] [--command=COMMAND]
                            The answer goes to the command's input, or is printed
  update-root-fs --new-root-dir=DIRECTORY

Other commands of Plymouth are accepted and do nothing.
";

/// Every answer but the one that somebody types is there at once, unless the splash hangs. A slow machine may take a
/// moment to draw.
const PATIENCE: Duration = Duration::from_secs(10);

/// Longer than any password that can be typed.
const LONGEST: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Tell(char, Option<String>),
    Ask {
        command: char,
        prompt: String,
        run: Option<String>,
        tries: u32,
    },
    Nothing,
}

/// `None` if it isn't understood.
fn parse(arguments: &[String]) -> Option<Action> {
    let (command, options) = arguments.split_first()?;
    let has = |name: &str| options.iter().any(|option| option == name);
    let value = |name: &str| {
        options.iter().enumerate().find_map(|(index, option)| {
            match option.strip_prefix(name)?.strip_prefix('=') {
                Some(value) => Some(value.to_owned()),
                None if option == name => options.get(index + 1).cloned(),
                None => None,
            }
        })
    };
    let tries = value("--number-of-tries").map_or(Some(1), |n| n.parse().ok())?;
    let ask = |command| Action::Ask {
        command,
        prompt: value("--prompt").unwrap_or_default(),
        run: value("--command"),
        tries,
    };
    let (name, given) = match command.split_once('=') {
        Some((name, given)) => (name, Some(given.to_owned())),
        None => (command.as_str(), options.first().cloned()),
    };
    Some(match name.strip_prefix("--").unwrap_or(name) {
        "ping" => Action::Tell('P', None),
        "quit" if has("--retain-splash") => Action::Tell('Q', Some("\u{1}".into())),
        "quit" => Action::Tell('Q', None),
        "deactivate" => Action::Tell('D', None),
        "reactivate" => Action::Tell('r', None),
        "show-splash" => Action::Tell('$', None),
        "hide-splash" => Action::Tell('H', None),
        "has-active-vt" => Action::Tell('V', None),
        "change-mode" => {
            let mode = options.iter().find_map(|option| option.strip_prefix("--"));
            Action::Tell('C', Some(mode?.into()))
        }
        "system-update" => Action::Tell('u', Some(value("--progress")?)),
        "display-message" | "message" => Action::Tell('M', Some(value("--text")?)),
        "hide-message" => Action::Tell('m', Some(value("--text")?)),
        "ask-for-password" => ask('*'),
        "ask-question" => ask('W'),
        "newroot" => Action::Tell('R', Some(given?)),
        "update-root-fs" => match value("--new-root-dir") {
            Some(directory) => Action::Tell('R', Some(directory)),
            None => Action::Nothing,
        },
        "sysinit" | "update" | "pause-progress" | "unpause-progress" | "report-error"
        | "details" | "reload" | "ignore-keystroke" => Action::Nothing,
        _ => return None,
    })
}

pub fn run(arguments: &[String]) -> ExitCode {
    if arguments.iter().any(|a| a == "--help" || a == "-h") {
        let _ = io::stdout().write_all(HELP.as_bytes());
        return ExitCode::SUCCESS;
    }
    // `plymouth --wait quit` does both, one after the other
    let commands: Vec<_> = arguments
        .iter()
        .filter(|a| *a != "--wait")
        .cloned()
        .collect();
    let waits = commands.len() < arguments.len();
    let action = match commands.is_empty() && waits {
        true => Some(Action::Nothing),
        false => parse(&commands),
    };
    let Some(action) = action else {
        let _ = io::stderr().write_all(HELP.as_bytes());
        return ExitCode::from(2);
    };
    // Without a splash anybody can take its place, which is the same as if there was none
    let stream = process::connect_to_root(protocol::SOCKET, PATIENCE);
    let done = match (action, stream) {
        // Without a splash there is nothing to wait for
        (_, Err(_)) if waits => Ok(true),
        (_, Err(error)) => Err(error),
        (action, Ok(mut stream)) => carry_out(&mut stream, action).and_then(|done| {
            stream.set_read_timeout(None)?;
            while waits && stream.read(&mut [0; 16])? > 0 {}
            Ok(done)
        }),
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        // Scripts ask this way whether there is a splash
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

fn carry_out(stream: &mut UnixStream, action: Action) -> io::Result<bool> {
    match action {
        Action::Nothing => Ok(true),
        Action::Tell(command, argument) => {
            stream.set_read_timeout(Some(PATIENCE))?;
            Ok(send(stream, command, argument.as_deref())? == DONE)
        }
        Action::Ask {
            command,
            prompt,
            run,
            tries,
        } => {
            for _ in 0..tries.max(1) {
                if send(stream, command, Some(&prompt))? != ANSWER {
                    return Ok(false);
                }
                let answer = answer(stream)?;
                let Some(run) = &run else {
                    io::stdout().write_all(answer.bytes())?;
                    return Ok(true);
                };
                if hand_to(run, &answer)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

/// Returns the first byte of the reply, which comes when it is carried out.
fn send(stream: &mut UnixStream, command: char, argument: Option<&str>) -> io::Result<u8> {
    let request = protocol::request(command, argument)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the text is too long"))?;
    stream.write_all(&request)?;
    let mut reply = [0];
    stream.read_exact(&mut reply)?;
    let [reply] = reply;
    Ok(reply)
}

fn answer(stream: &mut UnixStream) -> io::Result<Secret> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_ne_bytes(length) as usize;
    let mut buffer = [0; LONGEST];
    let mut secret = Secret::new();
    let read = match buffer.get_mut(..length) {
        Some(answer) => stream.read_exact(answer).map(|()| secret.extend(answer)),
        None => Ok(false),
    };
    buffer.zeroize();
    match read? {
        true => Ok(secret),
        false => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn hand_to(command: &str, answer: &Secret) -> io::Result<bool> {
    let mut child = Command::new("/bin/sh")
        .args(["-c", command])
        .stdin(Stdio::piped())
        .spawn()?;
    if let Some(mut input) = child.stdin.take() {
        // It may have ended without reading it
        let _ = input.write_all(answer.bytes());
    }
    Ok(child.wait()?.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_others_call_it() {
        let action = |line: &str| {
            let words: Vec<_> = line.split(' ').map(str::to_owned).collect();
            parse(&words)
        };
        let tell = |command, argument: &str| {
            Some(Action::Tell(
                command,
                (!argument.is_empty()).then(|| argument.to_owned()),
            ))
        };
        assert_eq!(action("--ping"), tell('P', ""));
        assert_eq!(action("quit --retain-splash"), tell('Q', "\u{1}"));
        assert_eq!(action("--quit"), tell('Q', ""));
        assert_eq!(action("--newroot=/sysroot"), tell('R', "/sysroot"));
        let root = "update-root-fs --new-root-dir=/sysroot";
        assert_eq!(action(root), tell('R', "/sysroot"));
        assert_eq!(action("update-root-fs --read-write"), Some(Action::Nothing));
        assert_eq!(action("change-mode --updates"), tell('C', "updates"));
        assert_eq!(action("display-message --text hi"), tell('M', "hi"));
        assert_eq!(action("message --text=a=b"), tell('M', "a=b"));
        assert_eq!(
            action("ask-for-password --prompt=PIN --number-of-tries=3 --command=cat"),
            Some(Action::Ask {
                command: '*',
                prompt: "PIN".into(),
                run: Some("cat".into()),
                tries: 3
            })
        );
        assert_eq!(action("ask-question --number-of-tries=x"), None);
        assert_eq!(action("dance"), None);
    }
}
