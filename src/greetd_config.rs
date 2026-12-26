//! A second login screen, for another user while the session of the first one stays locked.
//!
//! greetd serves one virtual terminal. For another one `greetlock-greeter@.service` runs a second greetd with the
//! config of the first, changed where it has to be. This makes that config. It runs as root, and what it is given
//! comes from a user: the session they came from and the user they want.

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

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
    if !crate::login1::may_open_greeter(from).map_err(|e| Error::Logind(e.to_string()))? {
        return Err(Error::From(from.into()));
    }
    let text = std::fs::read_to_string(GREETD).map_err(|e| file(Path::new(GREETD))(&e))?;
    let config = convert(&text, from, user)?;
    if let Some(folder) = output.parent() {
        let mut builder = std::fs::DirBuilder::new();
        let created = builder.recursive(true).mode(0o755).create(folder);
        created.map_err(|e| file(folder)(&e))?;
    }
    std::fs::write(output, config).map_err(|e| file(output)(&e))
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

fn convert(text: &str, from: &str, user: &str) -> Result<String, Error> {
    let error = |e: &dyn std::fmt::Display| Error::File {
        path: GREETD.into(),
        error: e.to_string(),
    };
    let mut config: toml::Table = toml::from_str(text).map_err(|e| error(&e))?;
    // Logs somebody in without a password, once after the start of the machine
    config.remove("initial_session");
    let mut terminal = toml::Table::new();
    terminal.insert("vt".into(), "next".into());
    terminal.insert("switch".into(), true.into());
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
    fn keeps_the_rest_of_the_config() {
        let text = "[terminal]\nvt = 1\nswitch = false\n\
            [default_session]\ncommand = \"sway --config '/etc/a b'\"\nuser = \"greeter\"\n\
            [initial_session]\ncommand = \"sway\"\nuser = \"alice\"\n";
        let config: toml::Table = toml::from_str(&convert(text, "4", "bob").unwrap()).unwrap();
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
    fn needs_a_command() {
        assert!(matches!(
            convert("[terminal]\nvt = 1", "4", "bob"),
            Err(Error::Command)
        ));
    }
}
