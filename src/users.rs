//! Who can log in, into which sessions, and what they chose the last time.
#![allow(unsafe_code)]

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub full_name: String,
    pub uid: u32,
}

/// SAFETY: `entry` must have come from getpwuid or getpwent, with no other such call since.
unsafe fn user(entry: *const libc::passwd) -> Option<(User, String)> {
    let text = |p: *const c_char| {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: libc's strings end with zero and live until the next call.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    };
    // SAFETY: as the caller promises, or null.
    let entry = unsafe { entry.as_ref()? };
    let name = text(entry.pw_name);
    let full_name = text(entry.pw_gecos)
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let full_name = if full_name.is_empty() {
        name.clone()
    } else {
        full_name
    };
    Some((
        User {
            name,
            full_name,
            uid: entry.pw_uid,
        },
        text(entry.pw_shell),
    ))
}

/// The user this process runs as.
pub fn current() -> io::Result<User> {
    let uid = rustix::process::getuid().as_raw();
    // SAFETY: called before there are other threads, the result is copied at once.
    unsafe { user(libc::getpwuid(uid)) }
        .map(|(user, _)| user)
        .ok_or_else(|| io::Error::other(format!("there is no user with the id {uid}")))
}

/// Everybody who can log in, by their id. Asks libc, for users that aren't in `/etc/passwd`.
///
/// Must be called while there is only one thread, libc keeps the position in the list for the whole process.
pub fn all(hidden: &[String]) -> Vec<User> {
    let ids = login_ids(&std::fs::read_to_string("/etc/login.defs").unwrap_or_default());
    let mut users = Vec::new();
    // SAFETY: only one thread, see above. Each entry is copied before the next call.
    unsafe {
        libc::setpwent();
        while let Some((user, shell)) = user(libc::getpwent()) {
            if ids.contains(&user.uid) && can_log_in(&shell) && !hidden.contains(&user.name) {
                users.push(user);
            }
        }
        libc::endpwent();
    }
    users.sort_by_key(|user| user.uid);
    users.dedup_by(|a, b| a.name == b.name);
    users
}

fn can_log_in(shell: &str) -> bool {
    !matches!(shell.rsplit('/').next(), Some("nologin" | "false"))
}

fn login_ids(login_defs: &str) -> std::ops::RangeInclusive<u32> {
    let value = |name: &str| {
        login_defs.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next()? == name).then(|| words.next()?.parse().ok())?
        })
    };
    value("UID_MIN").unwrap_or(1000)..=value("UID_MAX").unwrap_or(60000)
}

/// A desktop to start, from a `.desktop` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The name of its file, which stays the same in all languages
    pub id: String,
    pub name: String,
    pub command: Vec<String>,
    pub desktop_names: String,
}

impl Session {
    pub fn environment(&self) -> Vec<String> {
        let mut environment = vec!["XDG_SESSION_TYPE=wayland".to_owned()];
        let names = self.desktop_names.trim_end_matches(';').replace(';', ":");
        if let Some(first) = names.split(':').next().filter(|n| !n.is_empty()) {
            environment.push(format!("XDG_SESSION_DESKTOP={first}"));
            environment.push(format!("XDG_CURRENT_DESKTOP={names}"));
        }
        environment
    }
}

/// Files in earlier folders win over ones of the same name in later ones.
pub fn sessions(folders: &[PathBuf]) -> Vec<Session> {
    let mut sessions = BTreeMap::new();
    for folder in folders {
        let Ok(files) = std::fs::read_dir(folder) else {
            continue;
        };
        for path in files
            .flatten()
            .map(|f| f.path())
            .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
        {
            let Some(id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            sessions
                .entry(id.clone())
                .or_insert_with(|| parse_session(id, &text));
        }
    }
    let mut sessions: Vec<_> = sessions.into_values().flatten().collect();
    sessions.sort_by(|a, b| a.name.cmp(&b.name));
    sessions
}

/// None if it isn't meant to be shown.
fn parse_session(id: String, text: &str) -> Option<Session> {
    let mut entry = BTreeMap::new();
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
        } else if let Some((key, value)) = line.split_once('=').filter(|_| inside) {
            entry.entry(key.trim()).or_insert(value.trim());
        }
    }
    let get = |key| entry.get(key).copied().unwrap_or_default();
    if get("Hidden") == "true" || get("NoDisplay") == "true" || get("Name").is_empty() {
        return None;
    }
    let command = split_command(get("Exec"));
    (!command.is_empty()).then(|| Session {
        id,
        name: get("Name").into(),
        command,
        desktop_names: get("DesktopNames").into(),
    })
}

/// By the rules of the desktop entry specification: words, double quotes, and `%` codes, which mean nothing here.
fn split_command(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            '\\' if quoted => word.get_or_insert_default().extend(chars.next()),
            '%' if !quoted => {
                if chars.next() == Some('%') {
                    word.get_or_insert_default().push('%');
                }
            }
            c if c.is_whitespace() && !quoted => words.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// What the login screen remembers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub user: String,
    /// The id of the last session of each user
    pub sessions: BTreeMap<String, String>,
}

impl State {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        let save = || -> io::Result<()> {
            let new = path.with_extension("new");
            std::fs::write(&new, toml::to_string(self).map_err(io::Error::other)?)?;
            std::fs::rename(new, path)
        };
        if let Err(error) = save() {
            tracing::warn!(
                "can't remember the user and session in {}: {error}",
                path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        for (exec, expected) in [
            ("sway", &["sway"][..]),
            ("  sway  --debug ", &["sway", "--debug"]),
            (r#"sh -c "a \"b\" 100%" %U"#, &["sh", "-c", r#"a "b" 100%"#]),
            (r#"x """#, &["x", ""]),
            ("a%%b", &["a%b"]),
            ("", &[]),
        ] {
            assert_eq!(split_command(exec), expected, "{exec}");
        }
    }

    #[test]
    fn session_files() {
        let text = "[Desktop Entry]\nName=Sway\nName[de]=Schwung\nExec=sway\nDesktopNames=sway;wlroots;\n\
                    [Desktop Action x]\nExec=evil\n";
        let session = parse_session("sway".into(), text).unwrap();
        assert_eq!(
            (session.name.as_str(), session.command.as_slice()),
            ("Sway", &["sway".to_owned()][..])
        );
        assert_eq!(
            session.environment(),
            [
                "XDG_SESSION_TYPE=wayland",
                "XDG_SESSION_DESKTOP=sway",
                "XDG_CURRENT_DESKTOP=sway:wlroots"
            ]
        );
        assert_eq!(
            parse_session(
                "x".into(),
                "[Desktop Entry]\nName=X\nExec=x\nNoDisplay=true"
            ),
            None
        );
        assert_eq!(parse_session("x".into(), "[Desktop Entry]\nName=X"), None);
    }

    #[test]
    fn who_can_log_in() {
        assert_eq!(
            login_ids("#UID_MIN 5\nUID_MIN\t\t 500\nUID_MAX 600"),
            500..=600
        );
        assert_eq!(login_ids(""), 1000..=60000);
        assert!(can_log_in("/bin/bash") && can_log_in(""));
        assert!(!can_log_in("/usr/bin/nologin") && !can_log_in("/bin/false"));
        assert!(!all(&[]).iter().any(|user| user.uid == 0));
    }

    #[test]
    fn state_is_remembered() {
        let path =
            std::env::temp_dir().join(format!("greetlock-state-{}.toml", std::process::id()));
        let state = State {
            user: "a".into(),
            sessions: BTreeMap::from([("a.b".into(), "sway".into())]),
        };
        state.save(&path);
        assert_eq!(State::load(&path), state);
        std::fs::write(&path, "broken = ").unwrap();
        assert_eq!(State::load(&path), State::default());
        std::fs::remove_file(&path).unwrap();
    }
}
