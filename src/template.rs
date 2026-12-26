//! Variables in texts: `{name}`, `{time:%H:%M}`, `{prompt:%s…}`.
//!
//! What comes after the colon is the format: strftime's for the time, a text around `%s` for all others. A variable
//! that is empty right now leaves nothing behind, not even the text of its format. `{{` and `}}` are braces.

use std::time::Duration;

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
}

impl Variables {
    fn get(&self, name: &str) -> Option<&str> {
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
            _ => return None,
        })
    }
}

pub fn expand(template: &str, variables: &Variables, now: &jiff::ZonedDateTime) -> String {
    let mut out = String::with_capacity(template.len());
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
                let format = format.unwrap_or("%H:%M");
                out.push_str(
                    &jiff::fmt::strtime::format(format, now).unwrap_or_else(|_| format.into()),
                );
            } else if let Some(value) = variables.get(name) {
                match format {
                    Some(format) if !value.is_empty() => out.push_str(&format.replace("%s", value)),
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
    out
}

/// How long until a text with the time in it changes, if it has any.
pub fn next_change(template: &str, now: &jiff::ZonedDateTime) -> Option<Duration> {
    let formats = template
        .split("{time")
        .skip(1)
        .filter_map(|t| t.split('}').next());
    let mut found = None;
    for format in formats {
        let seconds = ["%S", "%s", "%T", "%c", "%X", "%r", "%-S", "%f"]
            .iter()
            .any(|s| format.contains(s));
        found = Some(found.unwrap_or(false) || seconds);
    }
    let into_second = Duration::from_nanos(u64::try_from(now.subsec_nanosecond()).unwrap_or(0));
    let second = Duration::from_secs(1).saturating_sub(into_second);
    found.map(|seconds| {
        if seconds {
            second
        } else {
            second + Duration::from_secs(u64::try_from(59 - now.second()).unwrap_or(0))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> jiff::ZonedDateTime {
        text.parse().unwrap()
    }

    #[test]
    fn expands() {
        let variables = Variables {
            name: "Alice".into(),
            prompt: "Code:".into(),
            ..Variables::default()
        };
        let now = at("2026-12-26T09:05:07[UTC]");
        for (template, expected) in [
            ("", ""),
            ("plain", "plain"),
            ("{time}", "09:05"),
            ("{time:%A, %-d %B}", "Saturday, 26 December"),
            ("Hi {name}!", "Hi Alice!"),
            ("{prompt:<%s>}{error:<%s>}", "<Code:>"),
            ("{{name}}", "{name}"),
            ("{nmae}", "{nmae}"),
            ("{name", "{name"),
            ("}ü{", "}ü{"),
        ] {
            assert_eq!(expand(template, &variables, &now), expected, "{template}");
        }
    }

    #[test]
    fn a_value_is_not_expanded_again() {
        let variables = Variables {
            name: "{user}".into(),
            user: "root".into(),
            ..Variables::default()
        };
        assert_eq!(
            expand("{name}", &variables, &at("2026-12-26T09:05:07[UTC]")),
            "{user}"
        );
    }

    #[test]
    fn changes_with_the_clock() {
        let now = at("2026-12-26T09:05:07.25[UTC]");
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
