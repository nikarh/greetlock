//! Small copies of the pictures of users, so that a large one is only decoded when it is new or has changed. Every user
//! has their own, also the one of the login screen, since nobody should have to trust those of somebody else.

use std::cell::OnceCell;
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use greetlock_os::files::{self, OwnDirectory};
use greetlock_render::Pixels;
use greetlock_render::decode::Error;

/// They are kept as squares with no more pixels than this at a side.
pub const SIDE: u32 = 512;

/// Of all copies together in bytes, which is enough for 60 of the largest.
const MOST: u64 = 64 << 20;

/// Where they are, if there is such a place. Without it everything takes only longer.
#[derive(Default)]
pub struct Avatars(OnceCell<Option<OwnDirectory>>);

fn directory() -> io::Result<OwnDirectory> {
    let variable = |name| {
        let path = std::env::var_os(name).map(PathBuf::from);
        path.filter(|path| path.is_absolute())
    };
    if let Some(cache) = variable("XDG_CACHE_HOME") {
        return OwnDirectory::make(&cache, &["greetlock", "avatars"]);
    }
    let home = variable("HOME").ok_or_else(|| io::Error::other("there is no home"))?;
    OwnDirectory::make(&home, &[".cache", "greetlock", "avatars"])
}

/// The name of the copy says which file it is of, and as it was when. With the time of the last change of anything about it,
/// as anybody can set the other one.
fn name(path: &Path, of: &Metadata) -> Option<String> {
    let path = path.to_str().filter(|path| path.starts_with('/'))?;
    let path = path.replace('%', "%25").replace('/', "%2F");
    let name = format!(
        "{}-{}-{}-{}.{}-{}.{}-{path}",
        of.dev(),
        of.ino(),
        of.len(),
        of.mtime(),
        of.mtime_nsec(),
        of.ctime(),
        of.ctime_nsec(),
    );
    // There can't be longer ones
    (name.len() <= 255).then_some(name)
}

/// The other way.
fn path(name: &str) -> Option<PathBuf> {
    let at = name.find("%2F")?;
    let path = name.get(at..)?.replace("%2F", "/").replace("%25", "%");
    Some(path.into())
}

impl Avatars {
    /// The first time, those of pictures that are gone or have changed are removed.
    fn directory(&self) -> Option<&OwnDirectory> {
        let open = || {
            let directory = directory().and_then(|directory| {
                clean(&directory)?;
                Ok(directory)
            });
            directory
                .inspect_err(|error| tracing::debug!("no copies of the users' pictures: {error}"))
                .ok()
        };
        self.0.get_or_init(open).as_ref()
    }

    /// The picture of a user, as a small square. Its file has to be there and readable, also if there is a copy.
    pub fn open(&self, path: &Path, most: usize) -> Result<Pixels, Error> {
        let broken = |error: io::Error| Error::Broken(error.to_string());
        let file = files::open_file(path).map_err(broken)?;
        let name = name(path, &file.metadata().map_err(broken)?);
        let place = name.as_deref().zip(self.directory());
        if let Some(small) = place.and_then(|(name, directory)| copy(directory, name, most)) {
            return Ok(small);
        }
        let large = Pixels::read(&file, most)?;
        let small = large.square(SIDE);
        // Of a small one there is nothing to gain
        if large.width.max(large.height) > SIDE
            && let Some((known, directory)) = place
        {
            keep(directory, known, &small, path, &file);
        }
        Ok(small)
    }
}

/// None if there is none, or it isn't what was written.
fn copy(directory: &OwnDirectory, name: &str, most: usize) -> Option<Pixels> {
    let file = directory.open(name).ok()?;
    // One that a decoder can't cope with must go as well
    let read = catch_unwind(AssertUnwindSafe(|| Pixels::read(&file, most)));
    match read.unwrap_or_else(|_| Err("the decoder crashed".into())) {
        Ok(small) if small.width == small.height && small.width <= SIDE => return Some(small),
        Ok(_) => tracing::debug!("{name} isn't a small picture"),
        Err(error) => tracing::debug!("{name}: {error}"),
    }
    let _ = directory.remove(name);
    None
}

fn keep(directory: &OwnDirectory, known: &str, small: &Pixels, path: &Path, file: &File) {
    // It may have changed while it was read
    let now = file.metadata().ok().and_then(|now| name(path, &now));
    if now.as_deref() != Some(known) {
        return;
    }
    let kept = small.to_png().map_err(|error| error.to_string());
    let kept = kept.and_then(|png| {
        let written = directory.write(known, &png, MOST);
        written.map_err(|error| error.to_string())
    });
    if let Err(error) = kept {
        tracing::debug!("no copy of {}: {error}", path.display());
    }
}

fn clean(directory: &OwnDirectory) -> io::Result<()> {
    for (known, _) in directory.files()? {
        let now = path(&known).and_then(|path| name(&path, &path.metadata().ok()?));
        if now.as_ref() != Some(&known) {
            directory.remove(&known)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const LIMIT: usize = 64 << 20;

    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Self {
            let name = format!("greetlock-avatars-{name}-{}", std::process::id());
            let place = std::env::temp_dir().join(name);
            std::fs::create_dir(&place).unwrap();
            Self(place)
        }

        /// As the next process would have it.
        fn avatars(&self) -> Avatars {
            let directory = OwnDirectory::make(&self.0, &["copies"]).unwrap();
            clean(&directory).unwrap();
            Avatars(OnceCell::from(Some(directory)))
        }

        fn copies(&self) -> Vec<PathBuf> {
            let copies = std::fs::read_dir(self.0.join("copies")).unwrap();
            copies.map(|entry| entry.unwrap().path()).collect()
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn png(side: u32, color: u8) -> Vec<u8> {
        let data = [color, color, color, 255].repeat((side * side) as usize);
        let picture = Pixels {
            width: side,
            height: side,
            data,
        };
        picture.to_png().unwrap()
    }

    fn look(avatars: &Avatars, path: &Path) -> (u32, u8) {
        let pixels = avatars.open(path, LIMIT).unwrap();
        assert_eq!(pixels.width, pixels.height);
        (pixels.width, pixels.data[0])
    }

    #[test]
    fn a_large_picture_is_only_decoded_once() {
        let place = Place::new("once");
        let path = place.0.join("alice 100%/é");
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, png(1000, 10)).unwrap();
        assert_eq!(look(&place.avatars(), &path), (SIDE, 10));
        let copies = place.copies();
        assert_eq!(copies.len(), 1);
        // Only a copy can look like this
        std::fs::write(&copies[0], png(SIDE, 77)).unwrap();
        assert_eq!(look(&place.avatars(), &path), (SIDE, 77));
        assert_eq!(place.copies(), copies);

        std::fs::write(&path, png(1000, 20)).unwrap();
        assert_eq!(look(&place.avatars(), &path), (SIDE, 20));
        let new = place.copies();
        assert!(
            new.len() == 1 && new != copies,
            "the old one is still there"
        );

        std::fs::remove_file(&path).unwrap();
        assert!(place.avatars().open(&path, LIMIT).is_err());
        assert_eq!(place.copies().len(), 0, "the picture is gone");
    }

    #[test]
    fn small_pictures_need_no_copy() {
        let place = Place::new("small");
        let path = place.0.join("alice");
        std::fs::write(&path, png(SIDE, 10)).unwrap();
        assert_eq!(look(&place.avatars(), &path), (SIDE, 10));
        assert_eq!(place.copies().len(), 0);
    }

    #[test]
    fn broken_copies_are_made_again() {
        let place = Place::new("broken");
        let path = place.0.join("alice");
        std::fs::write(&path, png(1000, 10)).unwrap();
        look(&place.avatars(), &path);
        let copy = place.copies().remove(0);
        let good = std::fs::read(&copy).unwrap();
        let half = &good[..good.len() / 2];
        for broken in [&b""[..], b"nonsense", half, &png(SIDE + 1, 77)] {
            std::fs::write(&copy, broken).unwrap();
            assert_eq!(look(&place.avatars(), &path), (SIDE, 10));
            assert_eq!(std::fs::read(&copy).unwrap(), good);
        }
        // Not even if it is a link to a picture
        std::fs::remove_file(&copy).unwrap();
        std::os::unix::fs::symlink(&path, &copy).unwrap();
        assert_eq!(look(&place.avatars(), &path), (SIDE, 10));
    }

    #[test]
    fn a_picture_that_may_not_be_read_is_not_shown() {
        if File::open("/etc/shadow").is_ok() {
            return;
        }
        let place = Place::new("closed");
        let path = place.0.join("alice");
        std::fs::write(&path, png(1000, 10)).unwrap();
        let avatars = place.avatars();
        look(&avatars, &path);
        let closed = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(&path, closed).unwrap();
        assert!(avatars.open(&path, LIMIT).is_err());
        place.avatars();
        assert_eq!(place.copies().len(), 0);
    }

    #[test]
    fn works_without_a_place() {
        let place = Place::new("none");
        let path = place.0.join("alice");
        std::fs::write(&path, png(1000, 10)).unwrap();
        let none = Avatars(OnceCell::from(None));
        assert_eq!(look(&none, &path), (SIDE, 10));
        // And with one that nothing can be written to any more
        let avatars = place.avatars();
        std::fs::remove_dir(place.0.join("copies")).unwrap();
        assert_eq!(look(&avatars, &path), (SIDE, 10));
    }

    #[test]
    fn many_at_once() {
        let place = Place::new("many");
        let path = place.0.join("alice");
        std::fs::write(&path, png(1000, 10)).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| assert_eq!(look(&place.avatars(), &path), (SIDE, 10)));
            }
        });
        assert_eq!(place.copies().len(), 1);
    }
}
