//! Open a file with the OS default app.

use std::path::Path;

/// Open `path` with the default app for its extension. Must not block, and must not let the
/// opener write to the terminal (it would draw over the TUI).
pub fn open_file(path: &Path) -> std::io::Result<()> {
    let _ = path;
    todo!("agent C: open")
}
