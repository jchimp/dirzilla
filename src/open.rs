//! Open a file with the OS default app.

use std::path::Path;

/// Open `path` with the default app for its extension. Must not block, and must not let the
/// opener write to the terminal (it would draw over the TUI).
#[cfg(windows)]
pub fn open_file(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    // SAFETY: both strings are NUL-terminated and outlive the call; the null pointers are
    // documented as allowed for hwnd, parameters and directory.
    let ret = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    // The return value is only a fake HINSTANCE: above 32 means success, otherwise it is an
    // error code (2 = file not found, 31 = no association, ...).
    let code = ret as isize;
    if code > 32 {
        return Ok(());
    }
    let last = std::io::Error::last_os_error();
    if last.raw_os_error().is_some_and(|e| e != 0) {
        Err(last)
    } else {
        Err(std::io::Error::other(format!(
            "ShellExecuteW failed with code {code}"
        )))
    }
}

/// Open `path` with the default app for its extension. Must not block, and must not let the
/// opener write to the terminal (it would draw over the TUI).
#[cfg(not(windows))]
pub fn open_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(opener)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Own process group, so Ctrl+C in the TUI does not reach the opener.
        .process_group(0)
        .spawn()?;
    // Reap the child off the caller's thread: waiting here would block, and never waiting
    // would leave a zombie until rdirstat exits.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
