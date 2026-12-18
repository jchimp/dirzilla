//! Paths that name exactly one file.
//!
//! Windows changes a normal path before it opens it: a dot at the end of a name is dropped, and
//! so is a space at the end of the last name. `C:\x\data.` then opens `C:\x\data`, a different
//! file. A path that starts with `\\?\` is used as written.

use std::path::{Path, PathBuf};

/// `path` in the form the system opens without changing it.
///
/// On Windows this adds the `\\?\` prefix to an absolute path. Such a path must already be in
/// its final form (no `/`, `.` or `..` parts), which holds for anything built from
/// [`std::path::absolute`] plus file names. Other paths, and every path on other systems,
/// come back as they are.
#[cfg(windows)]
pub fn exact_path(path: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Prefix};

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return path.to_path_buf();
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    // "\\?\" does no clean-up, so a "/" would be taken as part of a name.
    if wide.contains(&u16::from(b'/')) {
        return path.to_path_buf();
    }
    let (head, rest) = match prefix.kind() {
        Prefix::Disk(_) if path.has_root() => (r"\\?\", &wide[..]),
        // `\\server\share\x` becomes `\\?\UNC\server\share\x`.
        Prefix::UNC(..) => (r"\\?\UNC\", &wide[2..]),
        // Already exact (`\\?\...`), a device path, or relative to a drive (`C:x`).
        _ => return path.to_path_buf(),
    };
    let mut out: Vec<u16> = head.encode_utf16().collect();
    out.extend_from_slice(rest);
    OsString::from_wide(&out).into()
}

/// `path` in the form the system opens without changing it.
#[cfg(not(windows))]
pub fn exact_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Text for people: `path` without the `\\?\` prefix that [`exact_path`] adds.
pub fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_prefix_rules() {
        let exact = |p: &str| exact_path(Path::new(p)).to_string_lossy().into_owned();
        assert_eq!(exact(r"C:\x\data."), r"\\?\C:\x\data.");
        assert_eq!(exact(r"C:\"), r"\\?\C:\");
        assert_eq!(exact(r"\\nas\share\a b "), r"\\?\UNC\nas\share\a b ");
        // Left alone: already exact, not absolute, or not in final form.
        for p in [r"\\?\C:\x", r"\\.\C:", r"C:x", r"x\y", "C:/x/y"] {
            assert_eq!(exact(p), p);
        }
    }

    #[test]
    fn display_drops_the_prefix() {
        assert_eq!(display_path(Path::new(r"\\?\C:\x\data.")), r"C:\x\data.");
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\nas\share\a")),
            r"\\nas\share\a"
        );
        assert_eq!(display_path(Path::new("/data/x")), "/data/x");
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let full = std::path::absolute(dir.path()).unwrap();
        let exact = exact_path(&full);
        assert!(exact.is_dir());
        assert_eq!(display_path(&exact), full.to_string_lossy());
    }
}
