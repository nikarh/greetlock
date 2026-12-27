//! The program in memory, for the shutdown: there it runs until the end, when the disks are let go of.

use std::io;
use std::path::Path;

use greetlock_os::process;

/// The dynamic loader, which has another name on each architecture.
const LOADER: &str = "ld.so";

/// To be started as `DIRECTORY/ld.so --library-path DIRECTORY/lib DIRECTORY/greetlock-splash`.
pub fn to(directory: &Path) -> io::Result<()> {
    let libraries = directory.join("lib");
    std::fs::create_dir_all(&libraries)?;
    std::fs::copy("/proc/self/exe", directory.join("greetlock-splash"))?;
    for library in process::libraries() {
        let Some(name) = library.file_name() else {
            continue;
        };
        std::fs::copy(&library, libraries.join(name))?;
        if name.as_encoded_bytes().starts_with(b"ld-linux") {
            std::fs::copy(&library, directory.join(LOADER))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn the_copy_runs_without_the_original_libraries() {
        let directory = std::env::temp_dir().join(format!("greetlock-copy-{}", std::process::id()));
        to(&directory).unwrap();
        let output = Command::new(directory.join(LOADER))
            .arg("--library-path")
            .arg(directory.join("lib"))
            .arg("--list")
            .arg(directory.join("greetlock-splash"))
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        let elsewhere: Vec<_> = text
            .lines()
            .filter(|line| line.contains("=>") && !line.contains(directory.to_str().unwrap()))
            .collect();
        assert!(text.contains("libc.so.6 =>"), "{text}");
        assert!(elsewhere.is_empty(), "{elsewhere:?}");
    }
}
