//! Variables in texts: `{name}`, `{time:%H:%M}`, `{prompt:%s…}`.
//!
//! What comes after the colon is the format: strftime's for the time, a text around `%s` for all others. A variable
//! that is empty right now leaves nothing behind, not even the text of its format. Of several, as in
//! `{error|info|"Hello"}`, it is the first one that isn't empty. `{{` and `}}` are braces.

use std::time::Duration;

use greetlock_os::LocalTime;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Variables {
    pub user: String,
    /// The full name
    pub name: String,
    pub session: String,
    /// The keyboard layout
    pub layout: String,
    /// The same, but empty for the first one
    pub other_layout: String,
    /// What PAM or greetd asks for or says
    pub prompt: String,
    pub error: String,
    /// What else they say
    pub info: String,
    pub fingerprint: String,
    pub attempts: String,
    /// How to leave a login screen that was only visited
    pub back: String,
    /// What the boot is doing
    pub step: String,
    /// How long it still takes
    pub left: String,
    /// What went wrong in the boot
    pub failures: String,
}

impl Variables {
    fn get<'a>(&'a self, names: &'a str) -> Option<&'a str> {
        let mut found = "";
        for name in names.split('|') {
            let value = match name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
                Some(text) => text,
                // A typo is one also behind another that has a value now
                None => self.one(name)?,
            };
            if found.is_empty() {
                found = value;
            }
        }
        Some(found)
    }

    fn one(&self, name: &str) -> Option<&str> {
        Some(match name {
            "user" => &self.user,
            "name" => &self.name,
            "session" => &self.session,
            "layout" => &self.layout,
            "other_layout" => &self.other_layout,
            "prompt" => &self.prompt,
            "error" => &self.error,
            "info" => &self.info,
            "fingerprint" => &self.fingerprint,
            "attempts" => &self.attempts,
            "back" => &self.back,
            "step" => &self.step,
            "left" => &self.left,
            "failures" => &self.failures,
            _ => return None,
        })
    }
}

/// Replaces what is in `out`.
pub fn expand(out: &mut String, template: &str, variables: &Variables, now: &LocalTime) {
    out.clear();
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        if let Some(after) = from.strip_prefix("{{") {
            out.push('{');
            rest = after;
        } else if let Some(after) = from.strip_prefix("}}") {
            out.push('}');
            rest = after;
        } else if let Some((variable, after)) =
            from.strip_prefix('{').and_then(|f| f.split_once('}'))
        {
            let (name, format) = variable
                .split_once(':')
                .map_or((variable, None), |(n, f)| (n, Some(f)));
            if name == "time" {
                now.format(format.unwrap_or("%H:%M"), out);
            } else if let Some(value) = variables.get(name) {
                match format {
                    Some(format) if !value.is_empty() => {
                        for (i, part) in format.split("%s").enumerate() {
                            if i > 0 {
                                out.push_str(value);
                            }
                            out.push_str(part);
                        }
                    }
                    Some(_) => {}
                    None => out.push_str(value),
                }
            } else {
                // A typo is easier to find when it shows
                out.push('{');
                out.push_str(variable);
                out.push('}');
            }
            rest = after;
        } else {
            out.push_str(from.get(..1).unwrap_or_default());
            rest = from.get(1..).unwrap_or_default();
        }
    }
    out.push_str(rest);
}

/// How long until a text with the time in it changes, if it has any.
#[must_use]
pub fn next_change(template: &str, now: &LocalTime) -> Option<Duration> {
    let formats = template
        .split("{time")
        .skip(1)
        .filter_map(|t| t.split('}').next());
    let mut found = None;
    for format in formats {
        let seconds = ["%S", "%s", "%T", "%c", "%X", "%r", "%-S", "%_S"]
            .iter()
            .any(|s| format.contains(s));
        found = Some(found.unwrap_or(false) || seconds);
    }
    found.map(|seconds| {
        if seconds {
            now.until_next_second()
        } else {
            now.until_next_minute()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(template: &str, variables: &Variables) -> String {
        let mut out = "something else".into();
        let now = LocalTime::utc(Duration::from_secs(1_798_275_907));
        expand(&mut out, template, variables, &now);
        out
    }

    #[test]
    fn expands() {
        let variables = Variables {
            name: "Alice".into(),
            prompt: "Code:".into(),
            ..Variables::default()
        };
        for (template, expected) in [
            ("", ""),
            ("plain", "plain"),
            ("{time}", "09:05"),
            ("{time:%A, %-d %B}", "Saturday, 26 December"),
            ("Hi {name}!", "Hi Alice!"),
            ("{prompt:<%s>}{error:<%s>}", "<Code:>"),
            ("{error|name}", "Alice"),
            ("{error|info}", ""),
            ("{name|\"nobody\"}", "Alice"),
            ("{error|\"All fine\"}", "All fine"),
            ("{name|eror}", "{name|eror}"),
            ("{{name}}", "{name}"),
            ("{nmae}", "{nmae}"),
            ("{name", "{name"),
            ("}ü{", "}ü{"),
        ] {
            assert_eq!(expanded(template, &variables), expected, "{template}");
        }
    }

    #[test]
    fn a_value_is_not_expanded_again() {
        let variables = Variables {
            name: "{user}".into(),
            user: "root".into(),
            ..Variables::default()
        };
        assert_eq!(expanded("{name}", &variables), "{user}");
    }

    #[test]
    fn changes_with_the_clock() {
        let now = LocalTime::utc(Duration::from_millis(1_798_275_907_250));
        assert_eq!(next_change("{name}", &now), None);
        assert_eq!(
            next_change("{time:%S}", &now),
            Some(Duration::from_millis(750))
        );
        assert_eq!(
            next_change("{time}", &now),
            Some(Duration::from_millis(52_750))
        );
    }
}
