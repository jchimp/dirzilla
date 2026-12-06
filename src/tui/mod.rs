//! ratatui terminal UI: ncdu-style drill-down, one folder level at a time.

use std::path::PathBuf;

/// Run the TUI: scan `root` (made absolute by the caller), let the user browse.
/// Exports (`s`, `e`) go to `out_dir`.
///
/// Returns a message to print on stderr after the terminal is restored, if any
/// (for example "Scan cancelled." or "Cannot scan X: ...").
pub fn run(root: PathBuf, out_dir: PathBuf) -> std::io::Result<Option<String>> {
    let _ = (root, out_dir);
    todo!("agent C: tui")
}
