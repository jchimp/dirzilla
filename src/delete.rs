//! Delete a file or folder from disk.

use std::io;
use std::path::{Component, Path};

/// How to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Move to the Recycle Bin. Windows only; other systems delete permanently.
    Recycle,
    /// Delete for good.
    Permanent,
}

impl Mode {
    /// The mode this system can carry out. Only Windows has a Recycle Bin here.
    pub fn effective(self) -> Mode {
        if cfg!(windows) { self } else { Mode::Permanent }
    }
}

/// Refuse a path that can point to a different item than the one the scan showed.
///
/// Paths are rebuilt from names stored as text, and two kinds of name do not survive that:
/// - Bytes that are not valid Unicode became U+FFFD, which is itself a legal character in
///   another file's name.
/// - Windows drops a dot or space at the end of a name, so `data.` opens `data`. Such names
///   come from WSL or from programs that use `\\?\` paths.
///
/// Every part is checked, not only the last: a file inside `foo.` resolves to one inside `foo`.
pub fn check_path(path: &Path) -> io::Result<()> {
    for part in path.components() {
        let Component::Normal(name) = part else {
            continue;
        };
        let name = name.to_string_lossy();
        let reason = if name.contains('\u{fffd}') {
            "has characters that cannot be read"
        } else if cfg!(windows) && name.ends_with(['.', ' ']) {
            "ends in a dot or space, which Windows ignores"
        } else {
            continue;
        };
        return Err(io::Error::other(format!(
            "the name \"{name}\" {reason}, so a different item could be deleted"
        )));
    }
    Ok(())
}

/// Delete `path` (a file or a whole folder).
///
/// Paths that [`check_path`] refuses are not touched.
///
/// Symlinks and junctions are refused: the scan shows them with no size, and a recursive
/// delete through one could reach files outside the scanned folder.
pub fn delete_path(path: &Path, mode: Mode) -> io::Result<()> {
    check_path(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::other(
            "links and junctions cannot be deleted from rdirstat",
        ));
    }
    match mode.effective() {
        Mode::Recycle => recycle(path),
        // remove_dir_all does not follow links inside the folder.
        Mode::Permanent if meta.is_dir() => std::fs::remove_dir_all(path),
        Mode::Permanent => std::fs::remove_file(path),
    }
}

#[cfg(windows)]
fn recycle(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
    };

    // pFrom is a list of paths, each NUL-terminated, with one more NUL at the end.
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        // NOCONFIRMATION: rdirstat already asked. WANTNUKEWARNING overrides it in one case:
        // when the item cannot go to the Recycle Bin (too big, network drive), Windows asks
        // before it deletes for good instead of doing so silently.
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_WANTNUKEWARNING
            | FOF_NOERRORUI
            | FOF_SILENT) as u16,
        ..Default::default()
    };
    // SAFETY: `op` is fully initialised; `from` is double-NUL-terminated and outlives the call.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        // The codes are a mix of Win32 errors and legacy shell codes, so show the number.
        return Err(io::Error::other(format!("Recycle Bin error 0x{code:X}")));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(io::Error::other("cancelled"));
    }
    Ok(())
}

#[cfg(not(windows))]
fn recycle(_: &Path) -> io::Result<()> {
    unreachable!("Mode::effective maps Recycle to Permanent off Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_deletes_file_and_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::testutil::make_disk_tree(tmp.path());
        delete_path(&root.join("top.dat"), Mode::Permanent).unwrap();
        assert!(!root.join("top.dat").exists());
        delete_path(&root.join("many"), Mode::Permanent).unwrap();
        assert!(!root.join("many").exists());
        assert!(root.join("big").exists());
    }

    #[test]
    fn missing_path_fails() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(delete_path(&tmp.path().join("nope"), Mode::Permanent).is_err());
    }

    #[test]
    fn check_path_rules() {
        assert!(check_path(Path::new("/data/.git/a b.txt")).is_ok());
        assert!(check_path(Path::new("/data/../x")).is_ok());
        assert!(check_path(Path::new("/data/caf\u{fffd}.dat")).is_err());
        assert!(check_path(Path::new("/caf\u{fffd}/a.txt")).is_err());
        // Ordinary names off Windows.
        for p in ["/data/a.", "/data/a ", "/data/a./b.txt"] {
            assert_eq!(check_path(Path::new(p)).is_err(), cfg!(windows), "{p:?}");
        }
    }

    /// Scan `dir`, then try to delete the item reached by `names` the way the TUI does.
    #[cfg(any(windows, target_os = "linux"))]
    fn scan_and_delete(dir: &Path, names: &[&str]) -> io::Result<()> {
        let tree = crate::scanner::scan(dir, Default::default()).unwrap().tree;
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let id = tree.find_names(&names).expect("item is in the scan");
        delete_path(&tree.path(id), Mode::Permanent)
    }

    #[cfg(windows)]
    #[test]
    fn trailing_dot_or_space_spares_the_sibling() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // Only a `\\?\` path can create or see these names.
        let exact = |name: &str| std::path::PathBuf::from(format!(r"\\?\{}\{name}", dir.display()));
        fs::write(dir.join("data"), b"keep").unwrap();
        fs::write(exact("data."), b"odd").unwrap();
        fs::create_dir(dir.join("fold")).unwrap();
        fs::create_dir(exact("fold ")).unwrap();
        fs::create_dir(dir.join("foo")).unwrap();
        fs::write(dir.join("foo").join("a.txt"), b"keep").unwrap();
        fs::create_dir(exact("foo.")).unwrap();

        assert!(scan_and_delete(dir, &["data."]).is_err());
        assert!(scan_and_delete(dir, &["fold "]).is_err());
        assert!(delete_path(&dir.join("foo.").join("a.txt"), Mode::Permanent).is_err());
        for name in ["data", "data.", "fold", "fold ", r"foo\a.txt", "foo."] {
            assert!(exact(name).exists(), "{name:?} is gone");
        }
    }

    #[cfg(windows)]
    #[test]
    fn junction_is_refused_and_its_target_survives() {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::testutil::make_disk_tree(tmp.path());
        let holder = tmp.path().join("holder");
        std::fs::create_dir(&holder).unwrap();
        let junction = holder.join("junc");
        // Junctions need no special rights, unlike symlinks, so this test always runs.
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&root)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");

        assert!(delete_path(&junction, Mode::Permanent).is_err());
        assert!(delete_path(&junction, Mode::Recycle).is_err());
        assert!(junction.exists());
        // Deleting the folder that holds it removes the junction, not what it points to.
        delete_path(&holder, Mode::Permanent).unwrap();
        assert!(!holder.exists());
        assert!(root.join("top.dat").exists() && root.join("big").join("a.bin").exists());
    }

    // Linux only: macOS file systems refuse names that are not valid UTF-8.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_name_spares_the_lookalike() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let odd = tmp.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.dat"));
        let lookalike = tmp.path().join("caf\u{fffd}.dat");
        std::fs::write(&odd, b"odd").unwrap();
        std::fs::write(&lookalike, b"keep").unwrap();
        assert!(scan_and_delete(tmp.path(), &["caf\u{fffd}.dat"]).is_err());
        assert!(odd.exists() && lookalike.exists());
    }

    #[cfg(unix)]
    #[test]
    fn link_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::testutil::make_disk_tree(tmp.path());
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(delete_path(&link, Mode::Permanent).is_err());
        assert!(link.exists() && root.join("top.dat").exists());
    }

    /// Windows only: a real Recycle Bin call on a temp file. Ignored by default because each
    /// run leaves the file in the user's Recycle Bin. Run with `cargo test -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn recycle_removes_file() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("rdirstat-recycle-test.txt");
        std::fs::write(&f, b"x").unwrap();
        delete_path(&f, Mode::Recycle).unwrap();
        assert!(!f.exists());
    }
}
