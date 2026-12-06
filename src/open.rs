//! Open a file with the OS default app.

use std::path::Path;

/// Open `path` with the default app for its extension. Must not block, and must not let the
/// opener write to the terminal (it would draw over the TUI).
#[cfg(windows)]
pub fn open_file(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();

    // Some file handlers are COM objects, so Microsoft asks callers of ShellExecuteEx to
    // initialise COM on the thread first. The flags are the ones its docs give.
    // SAFETY: the reserved pointer must be null; the flags are valid COINIT values.
    let hr = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    // S_OK and S_FALSE each add one reference that we must release. RPC_E_CHANGED_MODE (COM
    // already set up in another mode) adds none; ShellExecuteEx still works then.
    let must_uninit = hr == S_OK || hr == S_FALSE;

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: finish the launch before returning, because the caller is a short-lived
        // export thread that ends right after this call. FLAG_NO_UI: no modal error box on
        // failure; the TUI shows its own warning from the returned error.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: wide.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: `info` is a valid, fully initialised struct with cbSize set; `verb` and `wide` are
    // NUL-terminated and outlive the call; the zeroed fields are documented as optional.
    let ok = unsafe { ShellExecuteExW(&mut info) } != 0;
    // Read the error before CoUninitialize, which could overwrite it.
    let result = if ok {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    };

    if must_uninit {
        // SAFETY: balances the successful CoInitializeEx above, on the same thread.
        unsafe { CoUninitialize() };
    }
    result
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// A missing file must fail fast. A modal error dialog would block until a human
    /// closes it, so a timeout here means SEE_MASK_FLAG_NO_UI is not in effect.
    #[test]
    fn missing_file_fails_without_blocking() {
        let path = std::env::temp_dir().join("rdirstat-no-such-file-7f3c2a.html");
        assert!(!path.exists());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(open_file(&path));
        });
        let res = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("open_file blocked for more than 10 s");
        assert!(res.is_err(), "expected an error, got {res:?}");
    }
}
