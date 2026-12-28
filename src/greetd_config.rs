//! A second login screen, for another user while the session of the first one stays locked.
//!
//! greetd serves one virtual terminal. For another one `greetlock-greeter@.service` runs a second greetd with the
//! config of the first, changed where it has to be. This makes that config. It runs as root, and what it is given
//! comes from a user: the session they came from and the user they want.

use std::fs::File;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::process::{Pid, PidfdFlags, pidfd_open};

use crate::{login1, next_terminal};

const GREETD: &str = "/etc/greetd/config.toml";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0:?} isn't SESSION:USER")]
    Instance(String),
    #[error("logind: {0}")]
    Logind(String),
    #[error("session {0:?} isn't on the screen, or there is a login screen already")]
    From(String),
    #[error("there is no user {0:?}")]
    User(String),
    #[error("{}: {error}", path.display())]
    File { path: PathBuf, error: String },
    #[error("{GREETD} has no command in [default_session]")]
    Command,
    #[error("the login screen draws nothing, so the lock screen is back")]
    NoLoginScreen,
}

pub fn write(instance: &str, output: &Path) -> Result<(), Error> {
    let file = |path: &Path| {
        let path = path.to_path_buf();
        move |error: &dyn std::fmt::Display| Error::File {
            path,
            error: error.to_string(),
        }
    };
    let (from, user) = parse(instance)?;
    if !crate::users::all(&[]).iter().any(|u| u.name == user) {
        return Err(Error::User(user.into()));
    }
    let text = std::fs::read_to_string(GREETD).map_err(|e| file(Path::new(GREETD))(&e))?;
    let folder = output.parent().unwrap_or(Path::new("/"));
    let mut builder = std::fs::DirBuilder::new();
    let created = builder.recursive(true).mode(0o755).create(folder);
    created.map_err(|e| file(folder)(&e))?;
    // Several can be started at the same moment, and logind only knows those that are there
    let _turn = wait_for_turn(&folder.join("lock")).map_err(|e| file(folder)(&e))?;
    let starts = is_one_starting(folder).map_err(|e| file(folder)(&e))?;
    if starts || !login1::may_open_greeter(from).map_err(|e| Error::Logind(e.to_string()))? {
        return Err(Error::From(from.into()));
    }
    let mark = output.with_extension(STARTING);
    std::fs::write(&mark, "").map_err(|e| file(&mark)(&e))?;
    // Only a lock screen stays on the displays until the login screen is there. For anything else greetd shows a terminal
    let locked = login1::is_session_locked(from).map_err(|e| Error::Logind(e.to_string()))?;
    let terminal = locked.then(next_terminal::find).and_then(|found| {
        found
            .inspect_err(|error| tracing::warn!("no terminal is free: {error}"))
            .ok()
    });
    let config = convert(&text, from, user, terminal)?;
    std::fs::write(output, config).map_err(|e| file(output)(&e))?;
    if let Some(terminal) = terminal
        && let Err(error) = next_terminal::show(terminal, from, output)
    {
        tracing::warn!("the console shows before the login screen: {error}");
    }
    Ok(())
}

/// Until the file is closed. Only root can open it, so nobody else can hold it.
fn wait_for_turn(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    let file = options.create(true).append(true).mode(0o600).open(path)?;
    file.lock()?;
    Ok(file)
}

/// Of a file next to the config, from the moment on that a login screen may start until logind knows it.
const STARTING: &str = "starting";

/// The unit removes both files in the end, whatever happened.
fn is_one_starting(folder: &Path) -> std::io::Result<bool> {
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == STARTING) && path.with_extension("toml").exists() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What `write` has put there: the terminal, if it was chosen already, and the session that the user came from.
fn read(config: &Path) -> Option<(u32, String)> {
    let table: toml::Table = toml::from_str(&std::fs::read_to_string(config).ok()?).ok()?;
    let number = table.get("terminal")?.get("vt")?.as_integer()?;
    let instance = config.file_stem()?.to_str()?;
    let (from, _) = instance.split_once(':')?;
    Some((number.try_into().ok()?, from.into()))
}

/// A login screen that hasn't drawn anything by then doesn't work.
const PATIENCE: Duration = Duration::from_secs(15);
/// The kernel doesn't tell when the picture on a display changes.
const LOOK_AGAIN: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 100_000_000,
};

/// Runs next to greetd, whose number systemd says, until its login screen is there. From then on logind says that one
/// waits, or that somebody has logged in there.
///
/// If the login screen draws nothing, this goes back to the lock screen and fails, and systemd then ends greetd.
pub fn started(config: &Path) -> Result<(), Error> {
    let start = Instant::now();
    let from = read(config).and_then(|(terminal, from)| {
        let watch = next_terminal::Watch::start(terminal, config);
        let watch = watch.inspect_err(|error| {
            tracing::warn!("can't tell whether the login screen draws: {error}");
        });
        Some((watch.ok()??, from))
    });
    let pid = std::env::var("MAINPID")
        .ok()
        .and_then(|pid| pid.parse().ok());
    let greetd = pid.and_then(Pid::from_raw);
    let greetd = greetd.and_then(|pid| pidfd_open(pid, PidfdFlags::empty()).ok());
    let greeter = greetd
        .as_ref()
        .map(|greetd| login1::wait_for_greeter(greetd, PATIENCE));
    if let Some(Err(error)) = greeter {
        tracing::warn!("logind: {error}");
    }
    let _ = std::fs::remove_file(config.with_extension(STARTING));
    let (Some(greetd), Some((watch, from))) = (greetd, from) else {
        return Ok(());
    };
    // Once it was there it isn't asked for again: a session comes after it, whatever that draws and however late
    let mut come = Ok(false);
    while matches!(come, Ok(false)) && start.elapsed() < PATIENCE {
        let mut polls = [PollFd::new(&greetd, PollFlags::IN)];
        // Once greetd is gone `ended` does the rest
        if !matches!(rustix::event::poll(&mut polls, Some(&LOOK_AGAIN)), Ok(0)) {
            return Ok(());
        }
        come = watch.has_come();
    }
    match come {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) => {
            tracing::warn!("can't tell whether there is a login screen: {error}");
            return Ok(());
        }
    }
    // greetd may take long to end. Whoever went to another terminal by themselves stays there
    if watch.is_seen().unwrap_or(true) {
        login1::show_locked_session(&from).map_err(|e| Error::Logind(e.to_string()))?;
    }
    Err(Error::NoLoginScreen)
}

/// After greetd, however it ended, also if `write` failed or was killed.
pub fn ended(config: &Path) {
    if let Some((terminal, from)) = read(config)
        && let Err(error) = next_terminal::leave(terminal, &from, config)
    {
        tracing::warn!("can't go back to the lock screen: {error}");
    }
    next_terminal::forget(config);
}

/// Only what is safe in a shell, too.
fn parse(instance: &str) -> Result<(&str, &str), Error> {
    let word = |s: &str, more: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || more.contains(c))
    };
    instance
        .split_once(':')
        .filter(|(from, user)| word(from, "") && word(user, "_-."))
        .ok_or_else(|| Error::Instance(instance.into()))
}

/// For a `terminal` that is on the screen already, or the next one that is free when greetd starts.
fn convert(text: &str, from: &str, user: &str, terminal: Option<u32>) -> Result<String, Error> {
    let error = |e: &dyn std::fmt::Display| Error::File {
        path: GREETD.into(),
        error: e.to_string(),
    };
    let mut config: toml::Table = toml::from_str(text).map_err(|e| error(&e))?;
    // Logs somebody in without a password, once after the start of the machine
    config.remove("initial_session");
    let vt = terminal.map_or_else(|| "next".into(), |number| i64::from(number).into());
    let terminal = toml::Table::from_iter([("vt".into(), vt), ("switch".into(), true.into())]);
    config.insert("terminal".into(), terminal.into());

    let session = config
        .get_mut("default_session")
        .and_then(toml::Value::as_table_mut);
    let command = session
        .and_then(|s| s.get_mut("command"))
        .ok_or(Error::Command)?;
    let original = command.as_str().ok_or(Error::Command)?;
    let quoted = original.replace('\'', r"'\''");
    *command = format!("env GREETLOCK_USER={user} GREETLOCK_FROM={from} sh -c '{quoted}'").into();
    toml::to_string(&config).map_err(|e| error(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances() {
        assert_eq!(parse("4:bob").unwrap(), ("4", "bob"));
        assert_eq!(parse("c2:some-one.else").unwrap(), ("c2", "some-one.else"));
        for wrong in [
            "",
            ":",
            "4:",
            ":bob",
            "bob",
            "4:-bob",
            "4:bob; reboot",
            "4:$(reboot)",
            "4:a:b",
            "../4:bob",
            "4:bob\n",
            "4:'bob'",
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn one_after_the_other() {
        let folder = std::env::temp_dir().join(format!("greetlock-starts-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let starts = || is_one_starting(&folder).unwrap();
        assert!(!starts());
        std::fs::write(folder.join("4:a.b.toml"), "").unwrap();
        assert!(!starts(), "somebody has logged in there");
        let config = folder.join("4:bob.toml");
        std::fs::write(config.with_extension(STARTING), "").unwrap();
        assert!(!starts(), "that one has ended");
        std::fs::write(&config, "").unwrap();
        assert!(starts());
        started(&config).unwrap();
        assert!(!starts());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn keeps_the_rest_of_the_config() {
        let text = "[terminal]\nvt = 1\nswitch = false\n\
            [default_session]\ncommand = \"sway --config '/etc/a b'\"\nuser = \"greeter\"\n\
            [initial_session]\ncommand = \"sway\"\nuser = \"alice\"\n";
        let config: toml::Table =
            toml::from_str(&convert(text, "4", "bob", None).unwrap()).unwrap();
        assert_eq!(config["terminal"]["vt"].as_str(), Some("next"));
        assert_eq!(config["terminal"]["switch"].as_bool(), Some(true));
        assert!(
            !config.contains_key("initial_session"),
            "nobody is logged in without a password"
        );
        assert_eq!(config["default_session"]["user"].as_str(), Some("greeter"));
        assert_eq!(
            config["default_session"]["command"].as_str(),
            Some(r"env GREETLOCK_USER=bob GREETLOCK_FROM=4 sh -c 'sway --config '\''/etc/a b'\'''")
        );
    }

    #[test]
    fn a_terminal_that_is_there_already() {
        let folder = std::env::temp_dir().join(format!("greetlock-config-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let config = folder.join("c4:some\\x2done.toml");
        let text = "[terminal]\nvt = 1\n[default_session]\ncommand = \"greeter\"\n";
        for (terminal, expected) in [(Some(3), Some((3, "c4".to_owned()))), (None, None)] {
            std::fs::write(&config, convert(text, "c4", "some-one", terminal).unwrap()).unwrap();
            assert_eq!(read(&config), expected);
        }
        std::fs::remove_dir_all(folder).unwrap();
        assert_eq!(read(&config), None);
    }

    #[test]
    fn needs_a_command() {
        assert!(matches!(
            convert("[terminal]\nvt = 1", "4", "bob", None),
            Err(Error::Command)
        ));
    }
}
