//! Walk a folder tree and build a [`Tree`] with rolled-up totals.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::disksize::DiskSizeFn;
use crate::model::Tree;

/// Snapshot sent to the progress callback.
#[derive(Debug, Clone)]
pub struct Progress {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub errors: u64,
    /// Folder being read.
    pub current: String,
}

/// Finished scan.
#[derive(Debug, Clone)]
pub struct ScanResult {
    pub tree: Tree,
    /// Unreadable folders plus entries that could not be stat'ed.
    pub errors: u64,
    pub elapsed: Duration,
}

#[derive(Debug)]
pub enum ScanError {
    /// The cancel flag was set.
    Cancelled,
    NotADirectory(PathBuf),
    Io(std::io::Error),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScanError::Cancelled => write!(f, "scan cancelled"),
            ScanError::NotADirectory(p) => write!(f, "not a folder: {}", p.display()),
            ScanError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ScanError {}

/// Progress callback.
pub type ProgressFn<'a> = Box<dyn FnMut(&Progress) + 'a>;

pub struct ScanOptions<'a> {
    /// Called at most every `progress_interval`, and once more at the end.
    pub on_progress: Option<ProgressFn<'a>>,
    /// When set, the scan stops and returns [`ScanError::Cancelled`]. Checked between folders.
    pub cancel: Option<&'a AtomicBool>,
    pub progress_interval: Duration,
    /// Override for size on disk; `None` means the platform estimate.
    pub disk_size: Option<DiskSizeFn>,
}

impl Default for ScanOptions<'_> {
    fn default() -> Self {
        ScanOptions {
            on_progress: None,
            cancel: None,
            progress_interval: Duration::from_millis(100),
            disk_size: None,
        }
    }
}

/// Scan `root` and return the tree.
///
/// `root` is made absolute with [`std::path::absolute`] (not `canonicalize`, which gives
/// `\?\` paths on Windows); the root node's name is that absolute path as a string.
/// Symlinks and junctions are listed as zero-size file nodes and never followed.
pub fn scan(root: &Path, opts: ScanOptions<'_>) -> Result<ScanResult, ScanError> {
    let _ = (root, opts);
    todo!("agent A: scanner")
}
