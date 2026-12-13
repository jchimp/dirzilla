//! Delete a file or folder from disk.

use std::io;
use std::path::Path;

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

/// Delete `path` (a file or a whole folder).
///
/// Symlinks and junctions are refused: the scan shows them with no size, and a recursive
/// delete through one could reach files outside the scanned folder.
pub fn delete_path(path: &Path, mode: Mode) -> io::Result<()> {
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
