//! Size-on-disk estimation per platform.
//!
//! Linux/macOS: allocated blocks (`st_blocks * 512`).
//! Windows: apparent size rounded up to the volume cluster size; compressed and sparse files ask
//! the OS (`GetCompressedFileSizeW`); cloud placeholders (offline / recall-on-open /
//! recall-on-data-access attributes) count as 0.

use std::fs::Metadata;
use std::path::Path;

/// `(metadata of the entry, full path of the entry) -> bytes on disk`.
pub type DiskSizeFn = Box<dyn Fn(&Metadata, &Path) -> u64 + Send + Sync>;

/// Cluster size used when the OS cannot tell us.
pub const DEFAULT_CLUSTER: u64 = 4096;

/// Build the platform size-on-disk function for a scan of `root`.
/// On Windows the volume holding `root` decides the cluster size.
pub fn make_disk_size_fn(root: &Path) -> DiskSizeFn {
    let _ = root;
    todo!("agent A: disksize")
}
