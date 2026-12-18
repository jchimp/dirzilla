//! Delete a file or folder from disk.

use std::io;
use std::path::{Component, Path};

use crate::paths::exact_path;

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

/// Refuse a path that the Recycle Bin cannot be trusted with.
///
/// The Windows shell takes a normal path only, and Windows drops a dot or space at the end of
/// a name in a normal path: `data.` would move `data` to the Recycle Bin. A permanent delete
/// has no such limit, because it uses [`exact_path`]. Every part is checked, not only the
/// last: a file inside `foo.` resolves to one inside `foo`.
///
/// Names that are not valid Unicode are refused too. Whether the shell handles them is not
/// known, and a permanent delete does.
pub fn check_path(path: &Path, mode: Mode) -> io::Result<()> {
    if !cfg!(windows) || mode.effective() == Mode::Permanent {
        return Ok(());
    }
    for part in path.components() {
        let Component::Normal(name) = part else {
            continue;
        };
        let reason = match name.to_str() {
            None => "has characters that are not valid Unicode",
            Some(text) if text.ends_with(['.', ' ']) => "ends in a dot or space",
            Some(_) => continue,
        };
        return Err(io::Error::other(format!(
            "the name \"{}\" {reason}, so it cannot go to the Recycle Bin. \
             Shift+Del deletes it permanently",
            name.to_string_lossy()
        )));
    }
    Ok(())
}

/// Delete `path` (a file or a whole folder). `path` is a normal absolute path, as
/// [`crate::model::Tree::path`] gives it.
///
/// Paths that [`check_path`] refuses are not touched.
///
/// Symlinks and junctions are refused: the scan shows them with no size, and a recursive
/// delete through one could reach files outside the scanned folder.
pub fn delete_path(path: &Path, mode: Mode) -> io::Result<()> {
    let mode = mode.effective();
    check_path(path, mode)?;
    // The exact path, so that `data.` is not opened as `data`.
    let exact = exact_path(path);
    let meta = std::fs::symlink_metadata(&exact)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::other(
            "links and junctions cannot be deleted from rdirstat",
        ));
    }
    match mode {
        Mode::Recycle => recycle(path),
        // remove_dir_all does not follow links inside the folder.
        Mode::Permanent if meta.is_dir() => std::fs::remove_dir_all(&exact),
        Mode::Permanent => std::fs::remove_file(&exact),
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
    #[cfg(windows)]
    use crate::model::Tree;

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
        let odd = ["/data/a.", "/data/a ", "/data/a./b.txt"];
        for p in odd {
            // Only the Windows Recycle Bin has a limit.
            let recycle = check_path(Path::new(p), Mode::Recycle);
            assert_eq!(recycle.is_err(), cfg!(windows), "{p:?}");
            assert!(check_path(Path::new(p), Mode::Permanent).is_ok(), "{p:?}");
        }
        for p in ["/data/.git/a b.txt", "/data/../x", "/data/caf\u{fffd}.dat"] {
            assert!(check_path(Path::new(p), Mode::Recycle).is_ok(), "{p:?}");
        }
    }

    /// Scan `dir`, then delete the item reached by `names` the way the TUI does.
    #[cfg(any(windows, target_os = "linux"))]
    fn scan_and_delete<S: AsRef<std::ffi::OsStr>>(
        dir: &Path,
        names: &[S],
        mode: Mode,
    ) -> io::Result<()> {
        let tree = crate::scanner::scan(dir, Default::default()).unwrap().tree;
        let id = tree.find_names(names).expect("item is in the scan");
        delete_path(&tree.path(id), mode)
    }

    #[cfg(windows)]
    #[test]
    fn trailing_dot_or_space_deletes_the_right_item() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // Only a `\\?\` path can create or see these names.
        let exact = |name: &str| exact_path(&dir.join(name));
        fs::write(dir.join("data"), b"keep").unwrap();
        fs::write(exact("data."), b"odd").unwrap();
        fs::create_dir(dir.join("fold")).unwrap();
        fs::create_dir(exact("fold ")).unwrap();
        fs::create_dir(dir.join("foo")).unwrap();
        fs::write(dir.join("foo").join("a.txt"), b"keep").unwrap();
        fs::create_dir(exact("foo.")).unwrap();
        fs::write(exact(r"foo.\a.txt"), b"odd").unwrap();
        fs::write(exact(r"foo.\b.txt"), b"odd").unwrap();
        let all = [
            "data",
            "data.",
            "fold",
            "fold ",
            r"foo\a.txt",
            r"foo.\a.txt",
        ];

        // The Recycle Bin cannot take them, and nothing is touched.
        assert!(scan_and_delete(dir, &["data."], Mode::Recycle).is_err());
        assert!(scan_and_delete(dir, &["fold "], Mode::Recycle).is_err());
        assert!(scan_and_delete(dir, &["foo.", "a.txt"], Mode::Recycle).is_err());
        for name in all {
            assert!(exact(name).exists(), "{name:?} is gone");
        }

        // A permanent delete removes the item itself, never the one with the similar name.
        scan_and_delete(dir, &["data."], Mode::Permanent).unwrap();
        scan_and_delete(dir, &["fold "], Mode::Permanent).unwrap();
        scan_and_delete(dir, &["foo.", "a.txt"], Mode::Permanent).unwrap();
        for name in ["data.", "fold ", r"foo.\a.txt"] {
            assert!(!exact(name).exists(), "{name:?} is still there");
        }
        for name in ["data", "fold", r"foo\a.txt", r"foo.\b.txt"] {
            assert!(exact(name).exists(), "{name:?} is gone");
        }
        scan_and_delete(dir, &["foo."], Mode::Permanent).unwrap();
        assert!(!exact("foo.").exists());
        assert!(exact(r"foo\a.txt").exists());
    }

    #[cfg(windows)]
    #[test]
    fn scan_reads_a_folder_that_ends_in_a_dot() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir(dir.join("foo")).unwrap();
        std::fs::write(dir.join("foo").join("plain.txt"), b"1").unwrap();
        let odd = exact_path(&dir.join("foo."));
        std::fs::create_dir(&odd).unwrap();
        std::fs::write(odd.join("odd.txt"), b"22").unwrap();

        let tree = crate::scanner::scan(dir, Default::default()).unwrap().tree;
        let kids = |name: &str| -> Vec<String> {
            let id = tree.find_child_dir(Tree::ROOT, name).unwrap();
            let kids = &tree.get(id).children;
            kids.iter().map(|&c| tree.get(c).name.to_string()).collect()
        };
        assert_eq!(kids("foo"), ["plain.txt"]);
        assert_eq!(kids("foo."), ["odd.txt"]);
        assert_eq!(tree.get(Tree::ROOT).size, 3);
        // Shown without the prefix.
        assert!(!tree.get(Tree::ROOT).name.starts_with(r"\\?\"));
        std::fs::remove_dir_all(&odd).unwrap();
    }

    // Linux only: macOS file systems refuse names that are not valid UTF-8.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_name_deletes_the_right_item() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let odd_name = OsStr::from_bytes(b"caf\xe9.dat");
        let odd = tmp.path().join(odd_name);
        // What the odd name looks like on screen. A different file.
        let lookalike = tmp.path().join("caf\u{fffd}.dat");
        std::fs::write(&odd, b"odd").unwrap();
        std::fs::write(&lookalike, b"keep").unwrap();

        scan_and_delete(tmp.path(), &[odd_name], Mode::Recycle).unwrap();
        assert!(!odd.exists() && lookalike.exists());
        std::fs::write(&odd, b"odd").unwrap();
        scan_and_delete(tmp.path(), &["caf\u{fffd}.dat"], Mode::Permanent).unwrap();
        assert!(odd.exists() && !lookalike.exists());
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
