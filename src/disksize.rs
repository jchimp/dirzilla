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
#[cfg(not(windows))]
pub fn make_disk_size_fn(root: &Path) -> DiskSizeFn {
    use std::os::unix::fs::MetadataExt;

    // Block counts already reflect sparse files and filesystem compression, so no root lookup.
    let _ = root;
    Box::new(|meta: &Metadata, _path: &Path| meta.blocks() * 512)
}

/// Build the platform size-on-disk function for a scan of `root`.
/// On Windows the volume holding `root` decides the cluster size.
#[cfg(windows)]
pub fn make_disk_size_fn(root: &Path) -> DiskSizeFn {
    let cluster = win::cluster_size(root);
    Box::new(move |meta: &Metadata, path: &Path| win::disk_size(meta, path, cluster))
}

/// `size` rounded up to a whole number of clusters.
#[cfg_attr(not(windows), allow(dead_code))]
fn round_up(size: u64, cluster: u64) -> u64 {
    size.div_ceil(cluster) * cluster
}

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::fs::Metadata;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SPARSE_FILE, GetCompressedFileSizeW,
        GetDiskFreeSpaceW, GetVolumePathNameW, INVALID_FILE_SIZE,
    };

    use super::{DEFAULT_CLUSTER, round_up};

    /// Cloud placeholders (OneDrive/Dropbox "online only") report a size but use no local
    /// clusters.
    pub(super) const ATTR_NOT_LOCAL: u32 = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    /// For these the cluster estimate is wrong, so ask the OS. They are rare, so the extra
    /// system call costs little.
    pub(super) const ATTR_ASK_OS: u32 = FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub(super) fn disk_size(meta: &Metadata, path: &Path, cluster: u64) -> u64 {
        size_from_attrs(meta.file_attributes(), meta.len(), cluster, || {
            compressed_size(path)
        })
    }

    /// The decision, apart from the OS calls, so tests can drive it with any attributes.
    pub(super) fn size_from_attrs(
        attrs: u32,
        len: u64,
        cluster: u64,
        ask_os: impl FnOnce() -> Option<u64>,
    ) -> u64 {
        if attrs & ATTR_NOT_LOCAL != 0 {
            return 0;
        }
        if attrs & ATTR_ASK_OS != 0
            && let Some(exact) = ask_os()
        {
            return round_up(exact, cluster);
        }
        round_up(len, cluster)
    }

    /// Bytes per cluster of the volume holding `root`; [`DEFAULT_CLUSTER`] if the OS call fails.
    pub(super) fn cluster_size(root: &Path) -> u64 {
        let path = wide(root.as_os_str());
        // MAX_PATH is not enough for long-path roots; 1024 matches the Python version.
        let mut volume = [0u16; 1024];
        // SAFETY: `path` is NUL-terminated and outlives the call; the length passed matches the
        // `volume` buffer.
        let ok = unsafe { GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), 1024) };
        if ok == 0 {
            return DEFAULT_CLUSTER;
        }
        let (mut sectors, mut bytes_per_sector, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
        // SAFETY: the OS wrote a NUL-terminated string into `volume`; the out-pointers point at
        // live locals.
        let ok = unsafe {
            GetDiskFreeSpaceW(
                volume.as_ptr(),
                &mut sectors,
                &mut bytes_per_sector,
                &mut free,
                &mut total,
            )
        };
        if ok == 0 || sectors == 0 || bytes_per_sector == 0 {
            return DEFAULT_CLUSTER;
        }
        u64::from(sectors) * u64::from(bytes_per_sector)
    }

    /// Allocated bytes for a compressed or sparse file, or `None` on error.
    fn compressed_size(path: &Path) -> Option<u64> {
        let path = wide(path.as_os_str());
        let mut high = 0u32;
        // A stale error code would make a valid 0xFFFFFFFF low word look like a failure.
        // SAFETY: SetLastError has no preconditions.
        unsafe { SetLastError(0) };
        // SAFETY: `path` is NUL-terminated and outlives the call; `high` is a live local.
        let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
        // INVALID_FILE_SIZE is also a valid low word, so only the error code tells failure apart.
        // SAFETY: GetLastError has no preconditions.
        if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != 0 {
            return None;
        }
        Some((u64::from(high) << 32) | u64::from(low))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_up_to_cluster() {
        assert_eq!(round_up(0, 4096), 0);
        assert_eq!(round_up(1, 4096), 4096);
        assert_eq!(round_up(4096, 4096), 4096);
        assert_eq!(round_up(4097, 4096), 8192);
        assert_eq!(round_up(3000, 512), 3072);
    }

    #[test]
    fn real_file_is_sane() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        std::fs::write(&path, vec![b'x'; 5000]).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let disk = make_disk_size_fn(dir.path())(&meta, &path);
        // Small files can live inside the MFT record on NTFS or in inline data elsewhere, so 0
        // is allowed; more than a large cluster above the size is not.
        assert!(disk <= 5000 + 2 * 1024 * 1024, "disk size {disk}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_attribute_rules() {
        use win::size_from_attrs;
        let never = || -> Option<u64> { panic!("must not ask the OS") };
        assert_eq!(size_from_attrs(0, 5000, 4096, never), 8192);
        assert_eq!(size_from_attrs(0x1000, 5000, 4096, never), 0);
        assert_eq!(size_from_attrs(0x40000, 5000, 4096, never), 0);
        assert_eq!(size_from_attrs(0x400000, 5000, 4096, never), 0);
        // Offline wins over compressed: a placeholder never asks the OS.
        assert_eq!(size_from_attrs(0x1000 | 0x800, 5000, 4096, never), 0);
        assert_eq!(size_from_attrs(0x800, 50_000, 4096, || Some(1000)), 4096);
        assert_eq!(size_from_attrs(0x200, 50_000, 4096, || Some(0)), 0);
        // OS call failed: fall back to the cluster estimate.
        assert_eq!(size_from_attrs(0x200, 5000, 4096, || None), 8192);
    }

    #[cfg(windows)]
    #[test]
    fn windows_cluster_size_is_power_of_two() {
        let dir = tempfile::tempdir().unwrap();
        let c = win::cluster_size(dir.path());
        assert!(c >= 512 && c.is_power_of_two(), "cluster {c}");
    }
}
