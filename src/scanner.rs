//! Walk a folder tree and build a [`Tree`] with rolled-up totals.

use std::any::Any;
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, ReadDir};
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::disksize::{DiskSizeFn, make_disk_size_fn};
use crate::model::{Node, NodeId, Tree};
use crate::paths::{display_path, exact_path};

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
    /// Folders read at the same time. 0 is treated as 1.
    pub threads: usize,
    /// Do not enter folders on another file system than the root (mounted disks, `/proc`).
    /// They are listed with [`Node::other_fs`] set. No effect on Windows, where mount points
    /// are links and never followed.
    pub one_file_system: bool,
}

impl Default for ScanOptions<'_> {
    fn default() -> Self {
        ScanOptions {
            on_progress: None,
            cancel: None,
            progress_interval: Duration::from_millis(100),
            disk_size: None,
            threads: default_threads(),
            one_file_system: false,
        }
    }
}

/// Most worker threads [`default_threads`] picks. Past this, an SSD gains little and the
/// readers only compete for the same disk.
pub const MAX_DEFAULT_THREADS: usize = 8;

/// The CPU count, capped at [`MAX_DEFAULT_THREADS`]; 1 when the OS cannot tell.
pub fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_DEFAULT_THREADS)
}

/// Scan `root` and return the tree.
///
/// `root` is made absolute with [`std::path::absolute`] (not `canonicalize`, which gives
/// `\?\` paths on Windows); the root node's name is that absolute path as a string.
/// Symlinks and junctions are listed as zero-size file nodes and never followed.
///
/// Up to `opts.threads` folders are read at the same time. A panic in a worker thread (for
/// example in the `disk_size` override) stops the other workers and is re-raised here.
pub fn scan(root: &Path, opts: ScanOptions<'_>) -> Result<ScanResult, ScanError> {
    scan_with(root, opts, |p| fs::read_dir(p))
}

/// The name of an entry: text to show, plus the real name when the text cannot hold it.
struct Name {
    text: Box<str>,
    /// Set only for a name that is not valid Unicode; see [`Tree::set_raw_name`].
    raw: Option<OsString>,
}

impl Name {
    fn new(name: &OsStr) -> Name {
        match name.to_string_lossy() {
            Cow::Borrowed(text) => Name {
                text: text.into(),
                raw: None,
            },
            Cow::Owned(text) => Name {
                text: text.into(),
                raw: Some(name.to_owned()),
            },
        }
    }
}

/// Add `node` under `parent` with `name`.
fn add_entry(tree: &mut Tree, parent: NodeId, name: Name, node: Node) -> NodeId {
    let id = tree.add_child(
        parent,
        Node {
            name: name.text,
            ..node
        },
    );
    if let Some(raw) = name.raw {
        tree.set_raw_name(id, raw);
    }
    id
}

/// One entry of a folder listing, as read by a worker.
enum Entry {
    /// Symlink or junction: listed, never followed.
    Link(Name),
    Dir(Name, PathBuf),
    /// Folder on another file system, not entered.
    OtherFs(Name),
    File {
        name: Name,
        size: u64,
        disk: u64,
    },
}

/// One whole folder, read by one worker.
struct Listing {
    id: NodeId,
    path: PathBuf,
    /// `Err` holds the [`strerror`] text of a folder that could not be opened.
    entries: Result<Vec<Entry>, String>,
    /// Entries skipped because they could not be read or stat'ed.
    bad: u64,
}

enum Msg {
    Listing(Listing),
    /// A worker saw the cancel flag.
    Cancelled,
    Panicked(Box<dyn Any + Send>),
}

/// What the UI shows for a folder with [`Node::other_fs`] set.
pub const OTHER_FS_NOTE: &str = "on another file system, not scanned (-x)";

/// Device id of the file system that holds `meta`'s file.
#[cfg(unix)]
fn device(meta: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.dev())
}

#[cfg(not(unix))]
fn device(_: &fs::Metadata) -> Option<u64> {
    None
}

/// Folders waiting to be read, shared by the workers.
struct Queue {
    /// Used as a stack: depth first keeps it short, and with one worker the folders are read
    /// in the same order as the old single-threaded scan.
    pending: Vec<(PathBuf, NodeId)>,
    stop: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        // Nothing panics while the lock is held, but a poisoned queue is still usable.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.wake.notify_all();
    }
}

/// Stops the workers when the coordinator leaves the scope by any path, including a panic in
/// the progress callback; otherwise idle workers would wait forever and the scope never ends.
struct StopOnDrop<'a>(&'a Shared);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// [`scan`] with the folder reader passed in, so tests can make one folder fail to open.
fn scan_with(
    root: &Path,
    mut opts: ScanOptions<'_>,
    read_dir: impl Fn(&Path) -> io::Result<ReadDir> + Sync,
) -> Result<ScanResult, ScanError> {
    let root = std::path::absolute(root).map_err(ScanError::Io)?;
    if !root.is_dir() {
        return Err(ScanError::NotADirectory(root));
    }
    let disk_size = opts
        .disk_size
        .take()
        .unwrap_or_else(|| make_disk_size_fn(&root));
    let threads = opts.threads.max(1);
    // `None` turns the check off: the option is not set, or this system has no device ids.
    let root_dev = if opts.one_file_system {
        fs::metadata(&root).ok().as_ref().and_then(device)
    } else {
        None
    };
    let cancel = opts.cancel;
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));

    let start = Instant::now();
    // None lets the first folder report at once, like Python's `last_report = 0`.
    let mut last_report: Option<Instant> = None;
    let (mut files, mut dirs, mut bytes, mut errors) = (0u64, 0u64, 0u64, 0u64);

    let root_name = Name::new(root.as_os_str());
    let mut tree = Tree::new(&root_name.text);
    if let Some(raw) = root_name.raw {
        tree.set_raw_name(Tree::ROOT, raw);
    }
    if cancelled() {
        return Err(ScanError::Cancelled);
    }

    let shared = Shared {
        queue: Mutex::new(Queue {
            // Folders are read by exact path, so a folder `foo.` is not read as `foo`. Every
            // path below comes from this one, so all of them are exact.
            pending: vec![(exact_path(&root), Tree::ROOT)],
            stop: false,
        }),
        wake: Condvar::new(),
    };

    thread::scope(|s| -> Result<(), ScanError> {
        let _stop = StopOnDrop(&shared);
        // Bounded, so fast workers cannot pile up listings faster than they are merged.
        let (tx, rx) = mpsc::sync_channel::<Msg>(threads * 4);
        for _ in 0..threads {
            let tx = tx.clone();
            let (shared, read_dir, disk_size) = (&shared, &read_dir, &disk_size);
            s.spawn(move || {
                let work =
                    AssertUnwindSafe(|| worker(shared, read_dir, disk_size, root_dev, cancel, &tx));
                if let Err(payload) = panic::catch_unwind(work) {
                    let _ = tx.send(Msg::Panicked(payload));
                }
            });
        }
        // Only workers hold senders now, so `recv` fails if they all exit early.
        drop(tx);

        // Folders queued or being read. Only the coordinator changes it, so no atomics.
        let mut outstanding = 1usize;
        while outstanding > 0 {
            let msg = rx.recv().map_err(|_| {
                ScanError::Io(io::Error::other("scan workers stopped unexpectedly"))
            })?;
            let listing = match msg {
                Msg::Listing(l) => l,
                Msg::Cancelled => return Err(ScanError::Cancelled),
                Msg::Panicked(payload) => panic::resume_unwind(payload),
            };
            if cancelled() {
                return Err(ScanError::Cancelled);
            }
            outstanding -= 1;
            errors += listing.bad;
            let id = listing.id;
            // Children are added only here, after their parent exists, so every child id
            // is larger than its parent's, which `Tree::rollup` needs.
            let mut subdirs = Vec::new();
            match listing.entries {
                Err(msg) => {
                    tree.get_mut(id).error = Some(msg.into());
                    errors += 1;
                }
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Entry::Link(name) => {
                                add_entry(&mut tree, id, name, Node { ..Node::default() });
                            }
                            Entry::Dir(name, path) => {
                                let child = add_entry(
                                    &mut tree,
                                    id,
                                    name,
                                    Node {
                                        is_dir: true,
                                        ..Node::default()
                                    },
                                );
                                subdirs.push((path, child));
                                dirs += 1;
                            }
                            Entry::OtherFs(name) => {
                                // Not an error: the user asked for this.
                                add_entry(
                                    &mut tree,
                                    id,
                                    name,
                                    Node {
                                        is_dir: true,
                                        other_fs: true,
                                        error: Some(OTHER_FS_NOTE.into()),
                                        ..Node::default()
                                    },
                                );
                                dirs += 1;
                            }
                            Entry::File { name, size, disk } => {
                                add_entry(
                                    &mut tree,
                                    id,
                                    name,
                                    Node {
                                        size,
                                        disk_size: disk,
                                        files: 1,
                                        ..Node::default()
                                    },
                                );
                                files += 1;
                                bytes += size;
                            }
                        }
                    }
                }
            }
            if !subdirs.is_empty() {
                outstanding += subdirs.len();
                shared.lock().pending.extend(subdirs);
                shared.wake.notify_all();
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
                        current: display_path(&listing.path),
                    });
                }
            }
        }
        Ok(())
    })?;

    tree.rollup();
    if let Some(cb) = opts.on_progress.as_mut() {
        cb(&Progress {
            files,
            dirs,
            bytes,
            errors,
            current: tree.get(Tree::ROOT).name.to_string(),
        });
    }
    Ok(ScanResult {
        tree,
        errors,
        elapsed: start.elapsed(),
    })
}

/// Take folders from the queue and send each one's whole listing, until told to stop.
fn worker(
    shared: &Shared,
    read_dir: &(impl Fn(&Path) -> io::Result<ReadDir> + Sync),
    disk_size: &DiskSizeFn,
    root_dev: Option<u64>,
    cancel: Option<&AtomicBool>,
    tx: &SyncSender<Msg>,
) {
    loop {
        let (path, id) = {
            let mut q = shared.lock();
            loop {
                if q.stop {
                    return;
                }
                if let Some(job) = q.pending.pop() {
                    break job;
                }
                q = shared.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
            }
        };
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            let _ = tx.send(Msg::Cancelled);
            return;
        }
        let listing = read_folder(path, id, read_dir, disk_size, root_dev);
        // The coordinator has gone (cancel or panic): nothing left to do.
        if tx.send(Msg::Listing(listing)).is_err() {
            return;
        }
    }
}

/// Read one folder completely. Errors are recorded, never returned.
fn read_folder(
    path: PathBuf,
    id: NodeId,
    read_dir: &impl Fn(&Path) -> io::Result<ReadDir>,
    disk_size: &DiskSizeFn,
    root_dev: Option<u64>,
) -> Listing {
    let mut bad = 0;
    let entries = match read_dir(&path) {
        Err(e) => Err(strerror(&e)),
        Ok(rd) => {
            let mut out = Vec::new();
            for entry in rd {
                // One bad entry should not hide the rest of the folder.
                let Ok(entry) = entry else {
                    bad += 1;
                    continue;
                };
                let Ok(kind) = entry.file_type() else {
                    bad += 1;
                    continue;
                };
                let name = Name::new(&entry.file_name());
                // Following links risks loops and counting the same data twice. On Windows
                // this also covers junctions (name-surrogate reparse points) but not cloud
                // placeholder files.
                if kind.is_symlink() {
                    out.push(Entry::Link(name));
                    continue;
                }
                if kind.is_dir() {
                    // One more system call per folder, and only with `-x`. A folder that
                    // cannot be checked is entered; reading it then reports the error.
                    if let Some(root_dev) = root_dev
                        && let Ok(meta) = entry.metadata()
                        && device(&meta).is_some_and(|d| d != root_dev)
                    {
                        out.push(Entry::OtherFs(name));
                        continue;
                    }
                    out.push(Entry::Dir(name, entry.path()));
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    bad += 1;
                    continue;
                };
                out.push(Entry::File {
                    name,
                    size: meta.len(),
                    disk: disk_size(&meta, &entry.path()),
                });
            }
            Ok(out)
        }
    };
    Listing {
        id,
        path,
        entries,
        bad,
    }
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
    use crate::export_html::render_html;
    use crate::testutil::{fixed_cluster, make_disk_tree};
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// Thread counts the behaviour tests run with: the old one-folder-at-a-time order, and
    /// several folders at once.
    const THREADS: [usize; 2] = [1, 4];

    fn fixed(threads: usize) -> ScanOptions<'static> {
        ScanOptions {
            disk_size: Some(Box::new(|m: &fs::Metadata, _: &Path| {
                fixed_cluster(m.len())
            })),
            threads,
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

    /// Reader that fails for `blocked` and reads every other folder normally.
    fn blocking(blocked: PathBuf) -> impl Fn(&Path) -> io::Result<ReadDir> + Sync {
        move |p| {
            if p == blocked {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Access is denied",
                ))
            } else {
                fs::read_dir(p)
            }
        }
    }

    /// Run `f` on a thread and fail the test if it takes longer than `secs`, so a hang shows
    /// as a failure instead of a stuck test run.
    fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(panic::catch_unwind(AssertUnwindSafe(f)));
        });
        match rx.recv_timeout(Duration::from_secs(secs)) {
            Ok(Ok(v)) => v,
            Ok(Err(payload)) => panic::resume_unwind(payload),
            Err(_) => panic!("did not finish within {secs}s"),
        }
    }

    #[test]
    fn totals() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        for threads in THREADS {
            let result = scan(&root, fixed(threads)).unwrap();
            let r = result.tree.get(Tree::ROOT);
            assert_eq!(r.size, 3000 + 100 + 100 + 500);
            assert_eq!(r.files, 13);
            assert_eq!(r.dirs, 3);
            // Every non-empty file takes one 4 KB cluster.
            assert_eq!(r.disk_size, 13 * 4096);
            assert_eq!(result.errors, 0);
        }
    }

    #[test]
    fn zero_threads_means_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let result = scan(&root, fixed(0)).unwrap();
        assert_eq!(result.tree.get(Tree::ROOT).files, 13);
    }

    #[test]
    fn default_threads_is_capped() {
        let n = ScanOptions::default().threads;
        assert!((1..=MAX_DEFAULT_THREADS).contains(&n), "{n}");
        assert_eq!(n, default_threads());
    }

    #[test]
    fn node_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        for threads in THREADS {
            let tree = scan(&root, fixed(threads)).unwrap().tree;
            let big = child(&tree, Tree::ROOT, "big");
            let a = child(&tree, big, "a.bin");
            let expected = std::path::absolute(&root)
                .unwrap()
                .join("big")
                .join("a.bin");
            assert_eq!(tree.path(a), expected);
        }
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
        for threads in THREADS {
            let tree = scan(&root, fixed(threads)).unwrap().tree;
            let n = tree.get(child(&tree, Tree::ROOT, "loop"));
            assert!(!n.is_dir);
            assert_eq!((n.size, n.disk_size, n.files), (0, 0, 0));
            assert_eq!(tree.get(Tree::ROOT).files, 13);
        }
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

        for threads in THREADS {
            let tree = scan(&root, fixed(threads)).unwrap().tree;
            let id = child(&tree, Tree::ROOT, "junc");
            let n = tree.get(id);
            assert!(!n.is_dir);
            assert!(n.children.is_empty());
            assert_eq!((n.size, n.disk_size, n.files), (0, 0, 0));
            let r = tree.get(Tree::ROOT);
            assert_eq!((r.files, r.dirs, r.size), (13, 3, 3700));
        }
    }

    /// Needs a mount below a small folder: `/dev/shm` below `/dev`. Skips where that is not so.
    #[cfg(target_os = "linux")]
    #[test]
    fn one_file_system_does_not_enter_mounts() {
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &str| fs::metadata(p).map(|m| m.dev()).ok();
        if dev("/dev").is_none() || dev("/dev/shm").is_none() || dev("/dev") == dev("/dev/shm") {
            eprintln!("skipped: /dev/shm is not a separate mount here");
            return;
        }
        let probe = tempfile::NamedTempFile::new_in("/dev/shm").unwrap();
        let name = probe
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();

        let scan_dev = |one_file_system| {
            let opts = ScanOptions {
                one_file_system,
                ..fixed(2)
            };
            scan(Path::new("/dev"), opts).unwrap()
        };
        let all = scan_dev(false);
        let shm = child(&all.tree, Tree::ROOT, "shm");
        assert!(!all.tree.get(shm).other_fs);
        child(&all.tree, shm, &name);

        let one = scan_dev(true);
        let shm = one.tree.get(child(&one.tree, Tree::ROOT, "shm"));
        assert!(shm.is_dir && shm.other_fs);
        assert!(shm.children.is_empty());
        assert_eq!(shm.error.as_deref(), Some(OTHER_FS_NOTE));
        assert_eq!((shm.files, shm.size), (0, 0));
    }

    #[test]
    fn one_file_system_keeps_one_disk_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let opts = ScanOptions {
            one_file_system: true,
            ..fixed(2)
        };
        let result = scan(&root, opts).unwrap();
        let r = result.tree.get(Tree::ROOT);
        assert_eq!((r.files, r.dirs, r.size), (13, 3, 3700));
        assert_eq!(result.tree.find_other_fs(Tree::ROOT), None);
    }

    #[test]
    fn unreadable_dir_is_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let blocked = exact_path(&std::path::absolute(&root).unwrap().join("big"));
        for threads in THREADS {
            let result = scan_with(&root, fixed(threads), blocking(blocked.clone())).unwrap();
            let tree = &result.tree;
            let big = tree.get(child(tree, Tree::ROOT, "big"));
            assert_eq!(big.error.as_deref(), Some("Access is denied"));
            assert_eq!(result.errors, 1);
            assert_eq!(tree.get(Tree::ROOT).files, 11);
        }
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
        for threads in [1, 4, 8] {
            let opts = ScanOptions {
                cancel: Some(&flag),
                ..fixed(threads)
            };
            assert!(matches!(scan(&root, opts), Err(ScanError::Cancelled)));
        }
    }

    #[test]
    fn cancel_mid_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_big_tree(tmp.path());
        for threads in [1, 4, 8] {
            let root = root.clone();
            let calls = within(30, move || {
                let flag = AtomicBool::new(false);
                let calls = RefCell::new(0u32);
                let opts = ScanOptions {
                    cancel: Some(&flag),
                    progress_interval: Duration::ZERO,
                    // Set the flag from inside the scan, after a few folders are merged.
                    on_progress: Some(Box::new(|_: &Progress| {
                        *calls.borrow_mut() += 1;
                        if *calls.borrow() == 5 {
                            flag.store(true, Ordering::Relaxed);
                        }
                    })),
                    ..fixed(threads)
                };
                let r = scan(&root, opts);
                assert!(matches!(r, Err(ScanError::Cancelled)), "threads={threads}");
                calls.into_inner()
            });
            // Stopped at the first check after the flag; no final snapshot.
            assert_eq!(calls, 5, "threads={threads}");
        }
    }

    #[test]
    fn worker_panic_is_raised_not_hung() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_big_tree(tmp.path());
        for threads in [1, 4] {
            let root = root.clone();
            let caught = within(30, move || {
                let opts = ScanOptions {
                    disk_size: Some(Box::new(|m: &fs::Metadata, p: &Path| {
                        if p.ends_with("d3/d2/f1.dat") {
                            panic!("disk size failed");
                        }
                        fixed_cluster(m.len())
                    })),
                    threads,
                    ..ScanOptions::default()
                };
                panic::catch_unwind(AssertUnwindSafe(|| scan(&root, opts))).unwrap_err()
            });
            assert_eq!(caught.downcast_ref::<&str>(), Some(&"disk size failed"));
        }
    }

    #[test]
    fn not_a_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        let err = scan(&root.join("top.dat"), fixed(4)).unwrap_err();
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
        for threads in THREADS {
            let seen = RefCell::new(Vec::new());
            let opts = ScanOptions {
                on_progress: Some(Box::new(|p: &Progress| seen.borrow_mut().push(p.clone()))),
                progress_interval: Duration::ZERO,
                ..fixed(threads)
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
    }

    #[test]
    fn progress_is_throttled() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_disk_tree(tmp.path());
        for threads in THREADS {
            let mut calls = 0;
            let opts = ScanOptions {
                on_progress: Some(Box::new(|_: &Progress| calls += 1)),
                progress_interval: Duration::from_secs(3600),
                ..fixed(threads)
            };
            scan(&root, opts).unwrap();
            // The first folder reports at once; the rest fall inside the interval; then the final.
            assert_eq!(calls, 2);
        }
    }

    // ---- one thread and many threads give the same result ---------------------

    /// Write a tree of 8 + 8*8 + 8*8*6 = 456 folders under `parent/big`, 3 levels deep, with
    /// 0..=5 files of varied sizes (some empty) in each, plus one empty folder.
    fn make_big_tree(parent: &Path) -> PathBuf {
        let root = parent.join("big");
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        let mut seed = 0usize;
        let mut level = vec![root.clone()];
        for (depth, fanout) in [8, 8, 6].into_iter().enumerate() {
            let mut next = Vec::new();
            for dir in &level {
                for d in 0..fanout {
                    let sub = dir.join(format!("d{d}"));
                    fs::create_dir(&sub).unwrap();
                    seed += 1;
                    for f in 0..seed % 6 {
                        let len = (seed * 7919 + f * 104_729 + depth * 31) % 20_000;
                        fs::write(sub.join(format!("f{f}.dat")), vec![b'x'; len]).unwrap();
                    }
                    next.push(sub);
                }
            }
            level = next;
        }
        root
    }

    /// Per path: is_dir, size, disk_size, files, dirs, error, and child names in tree order.
    type Facts = (bool, u64, u64, u64, u64, Option<Box<str>>, Vec<Box<str>>);

    fn facts(tree: &Tree) -> BTreeMap<PathBuf, Facts> {
        (0..tree.len() as NodeId)
            .map(|id| {
                let n = tree.get(id);
                let kids = n
                    .children
                    .iter()
                    .map(|&c| tree.get(c).name.clone())
                    .collect();
                let f = (
                    n.is_dir,
                    n.size,
                    n.disk_size,
                    n.files,
                    n.dirs,
                    n.error.clone(),
                    kids,
                );
                (tree.path(id), f)
            })
            .collect()
    }

    /// The report with the parts that differ between runs (time stamp, scan time) fixed.
    fn report(mut result: ScanResult) -> String {
        result.elapsed = Duration::from_secs(1);
        let html = render_html(&result, 100_000);
        let i = html.find("\"generated\":\"").expect("generated field") + 13;
        let len = "YYYY-MM-DDTHH:MM:SS".len();
        format!("{}{}{}", &html[..i], "X".repeat(len), &html[i + len..])
    }

    #[test]
    fn threads_give_identical_results() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_big_tree(tmp.path());
        let blocked = std::path::absolute(&root).unwrap().join("d2").join("d5");
        // The scanner reads by exact path; the tree gives normal paths.
        let reader = || blocking(exact_path(&blocked));
        let run = |threads| scan_with(&root, fixed(threads), reader()).unwrap();

        let one = run(1);
        let r = one.tree.get(Tree::ROOT);
        // 457 folders minus the 6 inside the blocked one.
        assert_eq!(r.dirs, 457 - 6);
        assert!(r.files > 1000, "{}", r.files);
        assert_eq!(one.errors, 1);
        let one_facts = facts(&one.tree);
        assert_eq!(one_facts[&blocked].5.as_deref(), Some("Access is denied"));
        let one_report = report(one.clone());

        for threads in [4, 8] {
            // Repeat: a scheduling-dependent bug may not show on every run.
            for _ in 0..3 {
                let many = run(threads);
                assert_eq!(many.errors, one.errors);
                assert_eq!(many.tree.len(), one.tree.len());
                assert!(
                    facts(&many.tree) == one_facts,
                    "threads={threads}: trees differ"
                );
                assert!(
                    report(many) == one_report,
                    "threads={threads}: reports differ"
                );
            }
        }
    }

    #[test]
    fn many_threads_keep_child_ids_above_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = make_big_tree(tmp.path());
        let tree = scan(&root, fixed(8)).unwrap().tree;
        for id in 1..tree.len() as NodeId {
            assert!(tree.get(id).parent.unwrap() < id);
        }
    }
}
