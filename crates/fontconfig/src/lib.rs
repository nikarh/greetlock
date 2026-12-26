//! Which font to use, by the rules of the desktop.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::null_mut;

#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcPatternCreate() -> *mut c_void;
    fn FcPatternDestroy(pattern: *mut c_void);
    fn FcPatternAddString(pattern: *mut c_void, name: *const c_char, value: *const c_char)
    -> c_int;
    fn FcPatternAddInteger(pattern: *mut c_void, name: *const c_char, value: c_int) -> c_int;
    fn FcPatternAddBool(pattern: *mut c_void, name: *const c_char, value: c_int) -> c_int;
    fn FcPatternAddCharSet(
        pattern: *mut c_void,
        name: *const c_char,
        value: *const c_void,
    ) -> c_int;
    fn FcPatternGetString(
        pattern: *const c_void,
        name: *const c_char,
        n: c_int,
        value: *mut *mut c_char,
    ) -> c_int;
    fn FcPatternGetInteger(
        pattern: *const c_void,
        name: *const c_char,
        n: c_int,
        value: *mut c_int,
    ) -> c_int;
    fn FcCharSetCreate() -> *mut c_void;
    fn FcCharSetDestroy(set: *mut c_void);
    fn FcCharSetAddChar(set: *mut c_void, c: u32) -> c_int;
    fn FcConfigSubstitute(config: *mut c_void, pattern: *mut c_void, kind: c_int) -> c_int;
    fn FcDefaultSubstitute(pattern: *mut c_void);
    fn FcFontMatch(config: *mut c_void, pattern: *mut c_void, result: *mut c_int) -> *mut c_void;
    fn FcWeightFromOpenType(weight: c_int) -> c_int;
}

/// The file of the font that fits best, and which one in it. With `characters`: that has them.
#[must_use]
pub fn find(family: &str, weight: u16, characters: &[char]) -> Option<(PathBuf, u32)> {
    let family = CString::new(family).ok()?;
    // SAFETY: fontconfig starts itself on first use. The pattern and the set are ours until destroyed, and adding to a
    // pattern copies. The strings of the match are copied before it is destroyed. It locks what threads share.
    unsafe {
        let pattern = FcPatternCreate();
        if pattern.is_null() {
            return None;
        }
        FcPatternAddString(pattern, c"family".as_ptr(), family.as_ptr());
        FcPatternAddInteger(
            pattern,
            c"weight".as_ptr(),
            FcWeightFromOpenType(c_int::from(weight)),
        );
        FcPatternAddBool(pattern, c"outline".as_ptr(), 1);
        if !characters.is_empty() {
            let set = FcCharSetCreate();
            if !set.is_null() {
                for c in characters {
                    FcCharSetAddChar(set, u32::from(*c));
                }
                FcPatternAddCharSet(pattern, c"charset".as_ptr(), set);
                FcCharSetDestroy(set);
            }
        }
        FcConfigSubstitute(null_mut(), pattern, 0);
        FcDefaultSubstitute(pattern);
        let mut result = 0;
        let found = FcFontMatch(null_mut(), pattern, &raw mut result);
        FcPatternDestroy(pattern);
        if found.is_null() {
            return None;
        }
        let mut file = null_mut();
        let mut index = 0;
        let path = (FcPatternGetString(found, c"file".as_ptr(), 0, &raw mut file) == 0
            && !file.is_null())
        .then(|| PathBuf::from(OsStr::from_bytes(CStr::from_ptr(file).to_bytes())));
        FcPatternGetInteger(found, c"index".as_ptr(), 0, &raw mut index);
        FcPatternDestroy(found);
        // The upper half says which named instance of a variable font
        path.map(|path| (path, u32::try_from(index & 0xFFFF).unwrap_or(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_files() {
        let (file, _) = find("sans-serif", 400, &[]).unwrap();
        assert!(file.is_file());
        assert!(find("sans-serif", 700, &['a', 'ж']).is_some());
        assert!(find("no\0font", 400, &[]).is_none());
    }
}
