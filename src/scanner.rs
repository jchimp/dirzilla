//! Walk a folder tree and build a [`Tree`] with rolled-up totals.

use std::fmt;
use std::fs::{self, ReadDir};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::disksize::{DiskSizeFn, make_disk_size_fn};
use crate::model::{Node, NodeId, Tree};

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
    scan_with(root, opts, |p| fs::read_dir(p))
}

/// [`scan`] with the folder reader passed in, so tests can make one folder fail to open.
fn scan_with(
    root: &Path,
    mut opts: ScanOptions<'_>,
    mut read_dir: impl FnMut(&Path) -> io::Result<ReadDir>,
) -> Result<ScanResult, ScanError> {
    let root = std::path::absolute(root).map_err(ScanError::Io)?;
    if !root.is_dir() {
        return Err(ScanError::NotADirectory(root));
    }
    let disk_size = opts
        .disk_size
        .take()
        .unwrap_or_else(|| make_disk_size_fn(&root));

    let start = Instant::now();
    // None lets the first folder report at once, like Python's `last_report = 0`.
    let mut last_report: Option<Instant> = None;
    let (mut files, mut dirs, mut bytes, mut errors) = (0u64, 0u64, 0u64, 0u64);

    let root_name = root.to_string_lossy();
    let mut tree = Tree::new(&root_name);
    // An explicit stack instead of recursion: deep trees cannot overflow the thread stack.
    let mut stack: Vec<(PathBuf, NodeId)> = vec![(root.clone(), Tree::ROOT)];

    while let Some((path, id)) = stack.pop() {
        if opts.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ScanError::Cancelled);
        }
        match read_dir(&path) {
            Err(e) => {
                tree.get_mut(id).error = Some(strerror(&e).into());
                errors += 1;
            }
            Ok(entries) => {
                for entry in entries {
                    // One bad entry should not hide the rest of the folder.
                    let Ok(entry) = entry else {
                        errors += 1;
                        continue;
                    };
                    let Ok(kind) = entry.file_type() else {
                        errors += 1;
                        continue;
                    };
                    let name: Box<str> = entry.file_name().to_string_lossy().into();
                    // Following links risks loops and counting the same data twice. On
                    // Windows this also covers junctions (name-surrogate reparse points)
                    // but not cloud placeholder files.
                    if kind.is_symlink() {
                        tree.add_child(
                            id,
                            Node {
                                name,
                                ..Node::default()
                            },
                        );
                        continue;
                    }
                    if kind.is_dir() {
                        let child = tree.add_child(
                            id,
                            Node {
                                name,
                                is_dir: true,
                                ..Node::default()
                            },
                        );
                        stack.push((entry.path(), child));
                        dirs += 1;
                        continue;
                    }
                    let Ok(meta) = entry.metadata() else {
                        errors += 1;
                        continue;
                    };
                    let size = meta.len();
                    tree.add_child(
                        id,
                        Node {
                            name,
                            size,
                            disk_size: disk_size(&meta, &entry.path()),
                            files: 1,
                            ..Node::default()
                        },
                    );
                    files += 1;
                    bytes += size;
                }
            }
        }

        if let Some(cb) = opts.on_progress.as_mut() {
            let now = Instant::now();
            if last_report.is_none_or(|t| now - t >= opts.progress_interval) {
                last_report = Some(now);
                cb(&Progress {
                    files,
                    dirs,
                    bytes,
                    errors,
                    current: path.to_string_lossy().into_owned(),
                });
            }
        }
    }

    tree.rollup();
    if let Some(cb) = opts.on_progress.as_mut() {
        cb(&Progress {
            files,
            dirs,
            bytes,
            errors,
            current: root_name.into_owned(),
        });
    }
    Ok(ScanResult {
        tree,
        errors,
        elapsed: start.elapsed(),
    })
}

/// The OS message without Rust's " (os error N)" suffix, like Python's `strerror`.
fn strerror(e: &io::Error) -> String {
    let text = e.to_string();
    match e.raw_os_error() {
        Some(code) => match text.strip_suffix(&format!(" (os error {code})")) {
            Some(msg) => msg.to_owned(),
            None => text,
        },
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{fixed_cluster, make_disk_tree};
    use std::cell::RefCell;

    fn fixed() -> ScanOptions<'static> {
        ScanOptions {
            disk_size: Some(Box::new(|m: &fs::Metadata, _: &Path| {
                fixed_cluster(m.len())
            })),
            ..ScanOptions::default()
        }
    }

    fn child(tree: &Tree, parent: NodeId, name: &str) -> NodeId {
        tree.get(parent)
            .children
            .iter()
            .copied()
            .find(|&c| &*tree.get(c).name == name)
            .unwrap_or_else(|| panic!("no child {name}"))
    }

    #[test]
    fn totals() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let result = scan(&root, fixed()).unwrap();
        let r = result.tree.get(Tree::ROOT);
        assert_eq!(r.size, 3000 + 100 + 100 + 500);
        assert_eq!(r.files, 13);
        assert_eq!(r.dirs, 3);
        // Every non-empty file takes one 4 KB cluster.
        assert_eq!(r.disk_size, 13 * 4096);
        assert_eq!(result.errors, 0);
    }

    #[test]
    fn node_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let tree = scan(&root, fixed()).unwrap().tree;
        let big = child(&tree, Tree::ROOT, "big");
        let a = child(&tree, big, "a.bin");
        let expected = std::path::absolute(&root)
            .unwrap()
            .join("big")
            .join("a.bin");
        assert_eq!(tree.path(a), expected);
    }

    #[test]
    fn symlink_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let link = root.join("loop");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&root, &link);
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(&root, &link);
        if made.is_err() {
            // Windows needs Developer Mode or admin rights for symlinks.
            eprintln!("skipped: cannot create a symlink here");
            return;
        }
        let tree = scan(&root, fixed()).unwrap().tree;
        let n = tree.get(child(&tree, Tree::ROOT, "loop"));
        assert!(!n.is_dir);
        assert_eq!((n.size, n.disk_size, n.files), (0, 0, 0));
        assert_eq!(tree.get(Tree::ROOT).files, 13);
    }

    #[cfg(windows)]
    #[test]
    fn junction_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let link = root.join("junc");
        // Junctions need no special rights, unlike symlinks, so this test always runs.
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(&link)
            .arg(root.join("big"))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let tree = scan(&root, fixed()).unwrap().tree;
        let id = child(&tree, Tree::ROOT, "junc");
        let n = tree.get(id);
        assert!(!n.is_dir);
        assert!(n.children.is_empty());
        assert_eq!((n.size, n.disk_size, n.files), (0, 0, 0));
        let r = tree.get(Tree::ROOT);
        assert_eq!((r.files, r.dirs, r.size), (13, 3, 3700));
    }

    #[test]
    fn unreadable_dir_is_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let blocked = std::path::absolute(&root).unwrap().join("big");
        let result = scan_with(&root, fixed(), |p| {
            if p == blocked {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Access is denied",
                ))
            } else {
                fs::read_dir(p)
            }
        })
        .unwrap();
        let tree = &result.tree;
        let big = tree.get(child(tree, Tree::ROOT, "big"));
        assert_eq!(big.error.as_deref(), Some("Access is denied"));
        assert_eq!(result.errors, 1);
        assert_eq!(tree.get(Tree::ROOT).files, 11);
    }

    #[test]
    fn strerror_drops_os_error_suffix() {
        let e = io::Error::from_raw_os_error(2);
        let msg = strerror(&e);
        assert!(!msg.contains("os error"), "{msg}");
        assert!(!msg.is_empty());
    }

    #[test]
    fn cancel() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let flag = AtomicBool::new(true);
        let opts = ScanOptions {
            cancel: Some(&flag),
            ..fixed()
        };
        assert!(matches!(scan(&root, opts), Err(ScanError::Cancelled)));
    }

    #[test]
    fn not_a_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let err = scan(&root.join("top.dat"), fixed()).unwrap_err();
        assert!(matches!(err, ScanError::NotADirectory(_)));
    }

    #[test]
    fn real_disk_size_is_sane() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let r = scan(&root, ScanOptions::default()).unwrap().tree;
        let r = r.get(Tree::ROOT);
        // Platform estimate: not absurdly larger than apparent size.
        assert!(r.disk_size <= r.size + 13 * 2 * 1024 * 1024);
    }

    #[test]
    fn progress_ends_with_final_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let seen = RefCell::new(Vec::new());
        let opts = ScanOptions {
            on_progress: Some(Box::new(|p: &Progress| seen.borrow_mut().push(p.clone()))),
            progress_interval: Duration::ZERO,
            ..fixed()
        };
        let result = scan(&root, opts).unwrap();
        let seen = seen.into_inner();
        // One per folder (4) with a zero interval, plus the final one.
        assert_eq!(seen.len(), 5);
        let last = seen.last().unwrap();
        assert_eq!(
            (last.files, last.dirs, last.bytes, last.errors),
            (13, 3, 3700, 0)
        );
        assert_eq!(last.current, &*result.tree.get(Tree::ROOT).name);
    }

    #[test]
    fn progress_is_throttled() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let mut calls = 0;
        let opts = ScanOptions {
            on_progress: Some(Box::new(|_: &Progress| calls += 1)),
            progress_interval: Duration::from_secs(3600),
            ..fixed()
        };
        scan(&root, opts).unwrap();
        // The first folder reports at once; the rest fall inside the interval; then the final.
        assert_eq!(calls, 2);
    }
}
