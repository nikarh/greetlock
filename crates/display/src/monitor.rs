//! What displays call themselves, from their EDID: the same in the initramfs, without a compositor and in one, and whatever
//! they are plugged into.

use std::path::Path;

const DRM: &str = "/sys/class/drm";

/// Maker, model and serial number of the display on this output, such as `GSM LG ULTRAWIDE #1234`. Empty if it doesn't say.
/// `description`: the compositor's, for two cards that have outputs of the same name.
#[must_use]
pub fn name(output: &str, description: &str) -> String {
    let mut found: Vec<Monitor> = Vec::new();
    for entry in std::fs::read_dir(DRM).into_iter().flatten().flatten() {
        let file = entry.file_name();
        // card1-HDMI-A-1
        let is_it = file.to_str().and_then(|name| name.split_once('-'));
        if is_it.is_some_and(|(_, name)| name == output) {
            found.extend(read(&entry.path().join("edid")));
        }
    }
    let described = found.iter().position(|m| description.contains(&m.model));
    let monitor = found.into_iter().nth(described.unwrap_or(0));
    monitor
        .as_ref()
        .map_or_else(String::new, ToString::to_string)
}

fn read(edid: &Path) -> Option<Monitor> {
    Monitor::parse(&std::fs::read(edid).ok()?)
}

#[derive(Debug, PartialEq, Eq)]
struct Monitor {
    maker: String,
    model: String,
    serial: Option<String>,
}

impl std::fmt::Display for Monitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.maker, self.model)?;
        match &self.serial {
            Some(serial) => write!(f, " {serial}"),
            None => Ok(()),
        }
    }
}

impl Monitor {
    fn parse(edid: &[u8]) -> Option<Self> {
        const START: [u8; 8] = [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0];
        let edid = edid.first_chunk::<128>()?;
        if !edid.starts_with(&START) {
            return None;
        }
        let maker = u16::from_be_bytes([edid[8], edid[9]]);
        let letter = |shift: u16| char::from(b'@' + (maker >> shift & 31) as u8);
        // Texts of up to 13 characters: 0xFC is the name, 0xFF the serial number, and 0xFE anything, which for panels of
        // laptops ends with the name
        let texts = |kind: u8| {
            let texts = edid[54..126].as_chunks::<18>().0.iter();
            texts.filter_map(move |d| {
                let is_it = d[..3] == [0; 3] && d[3] == kind;
                let text = d[5..].split(|byte| *byte == b'\n').next()?;
                let text = String::from_utf8_lossy(text).trim().to_owned();
                let shows =
                    !text.is_empty() && text.chars().all(|c| c.is_ascii_graphic() || c == ' ');
                (is_it && shows).then_some(text)
            })
        };
        let product = u16::from_le_bytes([edid[10], edid[11]]);
        let model = texts(0xFC).next().or_else(|| texts(0xFE).next_back());
        Some(Self {
            maker: [10, 5, 0].map(letter).iter().collect(),
            model: model.unwrap_or_else(|| format!("0x{product:04X}")),
            serial: texts(0xFF).next(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edid(texts: &[(u8, &str)]) -> Vec<u8> {
        let mut edid = vec![0; 128];
        edid[1..7].fill(0xFF);
        // GSM, which is LG
        edid[8..12].copy_from_slice(&[0x1E, 0x6D, 0x71, 0x27]);
        for ((kind, text), to) in texts.iter().zip(edid[54..126].chunks_mut(18)) {
            to[3] = *kind;
            to[5..].fill(b' ');
            to[5..5 + text.len()].copy_from_slice(text.as_bytes());
            to[5 + text.len()] = b'\n';
        }
        edid
    }

    #[test]
    fn names() {
        for (texts, expected) in [
            (
                &[(0xFF, "#12"), (0xFC, "LG ULTRAWIDE")][..],
                "GSM LG ULTRAWIDE #12",
            ),
            (&[(0xFE, "MAKER"), (0xFE, "NE160QDM")], "GSM NE160QDM"),
            (&[(0xFD, "no text")], "GSM 0x2771"),
            (&[(0xFC, "bad\u{7}")], "GSM 0x2771"),
        ] {
            let monitor = Monitor::parse(&edid(texts)).unwrap();
            assert_eq!(monitor.to_string(), expected);
        }
        assert_eq!(Monitor::parse(&[]), None);
        assert_eq!(Monitor::parse(&[1; 256]), None);
    }
}
