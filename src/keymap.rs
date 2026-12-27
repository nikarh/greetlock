//! The layout of the keyboard, where there is no compositor that has one.

use greetlock_keys::Layout;
use greetlock_scene::config::Config;

#[derive(Debug, thiserror::Error)]
#[error(
    "/etc/vconsole.conf has the console keymap {0:?}, and what that is in xkb isn't known: set XKBLAYOUT there, or \
     layout under [splash] in the config"
)]
pub struct Unknown(String);

/// The one of this system.
pub fn layout(config: &Config) -> Result<Layout, Unknown> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let (console, keymaps) = ("/etc/vconsole.conf", "/usr/share/systemd/kbd-model-map");
    find(config, &read(console), &read(keymaps))
}

/// The value of a variable in a file like `/etc/vconsole.conf`.
pub fn variable(text: &str, name: &str) -> Option<String> {
    let value = text.lines().rev().find_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        (key.trim() == name).then_some(value.trim())
    })?;
    let value = value.trim_matches(['"', '\'']);
    (!value.is_empty()).then(|| value.to_owned())
}

/// `keymaps` is systemd's table of what the console's keymaps are in xkb.
fn find(config: &Config, console: &str, keymaps: &str) -> Result<Layout, Unknown> {
    let splash = &config.splash;
    if let Some(layout) = &splash.layout {
        return Ok(Layout {
            model: String::new(),
            layout: layout.clone(),
            variant: splash.variant.clone().unwrap_or_default(),
            options: splash.options.clone().unwrap_or_default(),
        });
    }
    let value = |name| variable(console, name).unwrap_or_default();
    let layout = value("XKBLAYOUT");
    if !layout.is_empty() {
        return Ok(Layout {
            model: value("XKBMODEL"),
            layout,
            variant: value("XKBVARIANT"),
            options: value("XKBOPTIONS"),
        });
    }
    let keymap = value("KEYMAP");
    if ["", "us", "@kernel"].contains(&keymap.as_str()) {
        return Ok(Layout {
            layout: "us".into(),
            ..Layout::default()
        });
    }
    let known = keymaps.lines().find_map(|line| {
        let mut columns = line.split_whitespace();
        if columns.next()? != keymap {
            return None;
        }
        let mut next = || columns.next().filter(|c| *c != "-").unwrap_or_default();
        let (layout, model, variant, options) = (next(), next(), next(), next());
        Some(Layout {
            model: model.into(),
            layout: layout.into(),
            variant: variant.into(),
            options: options.into(),
        })
    });
    known.ok_or(Unknown(keymap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const KEYMAPS: &str = "# console layout model variant options\n\
        de\tde\tpc105\t-\tterminate:ctrl_alt_bksp\n\
        dvorak us pc105 dvorak terminate:ctrl_alt_bksp\n";

    #[test]
    fn layouts() {
        let config = |text: &str| Config::parse(text, Path::new("test")).unwrap();
        let find = |text, console| {
            super::find(&config(text), console, KEYMAPS)
                .map(|l| (l.layout, l.variant, l.model))
                .map_err(|e| e.to_string())
        };
        let is = |l: &str, v: &str, m: &str| Ok((l.into(), v.into(), m.into()));
        assert_eq!(find("", ""), is("us", "", ""));
        assert_eq!(find("", "KEYMAP=dvorak\n"), is("us", "dvorak", "pc105"));
        assert_eq!(find("", "KEYMAP=\"de\"\n"), is("de", "", "pc105"));
        let both = "KEYMAP=us\nXKBLAYOUT=lv,ru\nXKBVARIANT=apostrophe,\n";
        assert_eq!(find("", both), is("lv,ru", "apostrophe,", ""));
        assert_eq!(find("[splash]\nlayout = \"fr\"\n", both), is("fr", "", ""));
        // A guess would only show when the password doesn't fit
        let error = find("", "KEYMAP=neo\n").unwrap_err();
        assert!(error.contains("neo"), "{error}");
    }
}
