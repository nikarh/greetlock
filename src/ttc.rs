//! Only some of the faces of a font collection, for the initramfs: a collection such as Inter's has dozens, in many
//! megabytes, and the splash draws with a few.

use std::collections::HashMap;

const TAG: &[u8] = b"ttcf";

fn number(content: &[u8], at: usize) -> Option<usize> {
    let bytes = content.get(at..at.checked_add(4)?)?;
    usize::try_from(u32::from_be_bytes(bytes.try_into().ok()?)).ok()
}

/// Where the table of tables of a face is, how long it is, and what of each one says where its data is.
fn face(content: &[u8], index: usize) -> Option<(&[u8], usize)> {
    if index >= number(content, 8)? {
        return None;
    }
    let start = number(content, 12 + 4 * index)?;
    let tables = content.get(start.checked_add(4)?..start.checked_add(6)?)?;
    let tables = usize::from(u16::from_be_bytes(tables.try_into().ok()?));
    let directory = content.get(start..start.checked_add(12 + 16 * tables)?)?;
    Some((directory, tables))
}

/// A collection with these faces of this one, in this order. What they share is there once. `None` if it isn't a
/// collection, or not one that can be read: then all of it is needed.
pub fn only(content: &[u8], faces: &[u32]) -> Option<Vec<u8>> {
    if content.get(..4)? != TAG {
        return None;
    }
    let faces: Vec<_> = faces
        .iter()
        .map(|index| face(content, usize::try_from(*index).ok()?))
        .collect::<Option<_>>()?;
    let header = 12 + 4 * faces.len();
    let directories: usize = faces.iter().map(|(directory, _)| directory.len()).sum();

    let mut result = Vec::from(TAG);
    result.extend(0x0001_0000_u32.to_be_bytes());
    result.extend(u32::try_from(faces.len()).ok()?.to_be_bytes());
    let mut at = header;
    for (directory, _) in &faces {
        result.extend(u32::try_from(at).ok()?.to_be_bytes());
        at += directory.len();
    }

    // The data of the tables, by where it was and how long it is
    let mut data = Vec::new();
    let mut placed = HashMap::new();
    for (directory, tables) in &faces {
        let mut directory = directory.to_vec();
        for table in 0..*tables {
            let record = 12 + 16 * table;
            let from = number(&directory, record + 8)?;
            let length = number(&directory, record + 12)?;
            let to = if let Some(to) = placed.get(&(from, length)) {
                *to
            } else {
                let to = header + directories + data.len();
                data.extend_from_slice(content.get(from..from.checked_add(length)?)?);
                // Tables start at a multiple of four
                data.resize(data.len().next_multiple_of(4), 0);
                placed.insert((from, length), to);
                to
            };
            let place = directory.get_mut(record + 8..record + 12)?;
            place.copy_from_slice(&u32::try_from(to).ok()?.to_be_bytes());
        }
        result.extend(directory);
    }
    result.extend(data);
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two faces that share a table, and a third one with another.
    fn collection() -> Vec<u8> {
        let mut content = Vec::from(TAG);
        let word = |content: &mut Vec<u8>, n: u32| content.extend(n.to_be_bytes());
        word(&mut content, 0x0001_0000);
        word(&mut content, 3);
        let directory = 12 + 16;
        for index in 0..3 {
            word(&mut content, 24 + index * directory);
        }
        let tables = 24 + 3 * directory;
        for offset in [tables, tables, tables + 8] {
            word(&mut content, 0x0001_0000);
            content.extend([0, 1, 0, 0, 0, 0, 0, 0]);
            content.extend(b"glyf");
            word(&mut content, 0);
            word(&mut content, offset);
            word(&mut content, 5);
        }
        content.extend(b"first\0\0\0other\0\0\0");
        content
    }

    fn table(content: &[u8], index: usize) -> &[u8] {
        let (directory, _) = face(content, index).unwrap();
        let from = number(directory, 20).unwrap();
        &content[from..from + number(directory, 24).unwrap()]
    }

    #[test]
    fn keeps_what_the_faces_need_and_no_more() {
        let all = collection();
        let some = only(&all, &[2, 0]).unwrap();
        assert_eq!(number(&some, 8), Some(2));
        assert_eq!(table(&some, 0), b"other");
        assert_eq!(table(&some, 1), b"first");
        let shared = only(&all, &[0, 1]).unwrap();
        assert_eq!(table(&shared, 0), table(&shared, 1));
        assert!(shared.len() < some.len());
    }

    #[test]
    fn leaves_what_it_cant_read() {
        let all = collection();
        assert_eq!(only(b"\0\x01\0\0 a font by itself", &[0]), None);
        assert_eq!(only(&all, &[3]), None);
        assert_eq!(only(&all[..all.len() - 12], &[2]), None);
    }
}
