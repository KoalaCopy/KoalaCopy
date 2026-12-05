pub mod buffer_pool;
mod cloud_volume;
pub mod device_topology;
#[cfg(windows)]
mod nvme_identity;
pub mod partition_layout;
#[cfg(windows)]
mod pnp_identity;
pub mod safe_commit;
pub mod source_inventory;
mod system_volume;
mod timestamps;
pub mod uncached_io;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sysinfo::Disks;
use thiserror::Error;
use walkdir::WalkDir;

pub use buffer_pool::{AlignedBuffer, BufferPool, PooledBufferMut, SharedChunk, PAGE_ALIGNMENT};
pub use cloud_volume::CloudProvider;
pub use device_topology::{inspect_device_topology, DeviceTopology};
pub use safe_commit::{
    canonicalize_with_missing, capture_file_identity, capture_open_file_identity,
    commit_new_file_no_replace, commit_new_file_no_replace_guarded, commit_replace_if_unchanged,
    commit_replace_if_unchanged_guarded, protect_file_for_commit, reject_hardlinked_file,
    reject_link_components, validate_destination_path, FileIdentity,
};
pub use source_inventory::{scan_source_inventory, InventoryExclusion, SourceInventory};
pub use system_volume::SystemOs;
pub use timestamps::{system_time_from_unix_parts, system_time_to_unix_parts};
mod runtime_lease;
pub use runtime_lease::{acquire_runtime_lease, RuntimeLease};
pub use uncached_io::{
    compute_readback_hashes, compute_readback_hashes_with_control,
    compute_readback_hashes_with_progress, sync_file_physical, ReadbackResult, UncachedIoError,
};

#[derive(Debug, Error)]
pub enum VfsError {
    #[error("path does not exist: {0}")]
    NotFound(PathBuf),
    #[error("I/O error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("walkdir error: {0}")]
    Walk(#[from] walkdir::Error),
}

/// Discovered media file entry with normalized forward-slash relative path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScannedFileEntry {
    pub abs_path: PathBuf,
    /// Relative path from source root using `/` separators (ASC MHL compliant).
    pub rel_path: String,
    pub size_bytes: u64,
    pub mtime_unix_secs: i64,
    pub mtime_nanos: u32,
}

/// Mounted storage volume summary for desktop UI & CLI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub name: String,
    pub mount_point: String,
    pub file_system: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub is_removable: bool,
    pub is_read_only: bool,
    /// Operating system installed on this volume, when it can be identified.
    #[serde(default)]
    pub system_os: Option<SystemOs>,
    /// Cloud service behind a mounted virtual/network disk, when identifiable.
    #[serde(default)]
    pub cloud_provider: Option<CloudProvider>,
}

/// Common OS metadata junk files excluded when `ignore_system_junk` is enabled.
const SYSTEM_JUNK_NAMES: &[&str] = &[
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    ".Spotlight-V100",
    ".Trashes",
    ".fseventsd",
    ".TemporaryItems",
    "System Volume Information",
    "$RECYCLE.BIN",
];

pub(crate) fn is_application_temporary_entry(name: &str) -> bool {
    [".koalacopy.", ".koalacopy-report."]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

pub(crate) fn is_application_report_entry(name: &str) -> bool {
    name.eq_ignore_ascii_case("_koalacopy_reports")
}

pub fn is_system_junk_entry(name: &str) -> bool {
    if name.starts_with("._")
        || is_application_temporary_entry(name)
        || is_application_report_entry(name)
    {
        return true;
    }
    SYSTEM_JUNK_NAMES
        .iter()
        .any(|junk| name.eq_ignore_ascii_case(junk))
}

#[cfg(test)]
mod cascade_scan_tests {
    #[test]
    fn cascade_scans_exclude_generated_reports_but_preserve_media() {
        let root = tempfile::tempdir().unwrap();
        let report_directory = root.path().join("_koalacopy_reports");
        std::fs::create_dir(&report_directory).unwrap();
        std::fs::write(report_directory.join("offload.html"), "report").unwrap();
        for name in [
            ".koalacopy.pending.part",
            ".koalacopy.pending.recovery",
            ".koalacopy-report.pending.part",
        ] {
            std::fs::write(root.path().join(name), "temporary").unwrap();
        }
        std::fs::write(root.path().join("clip.mov"), "media").unwrap();
        let files = super::scan_source_directory(root.path(), true).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].rel_path, "clip.mov");
        assert!(super::is_system_junk_entry("_KOALACOPY_REPORTS"));
        assert_eq!(
            super::scan_source_directory(root.path(), false)
                .unwrap()
                .len(),
            5
        );
    }
}

/// Recursively enumerates a source media card or directory in deterministic sorted order.
/// Never modifies the source volume.
pub fn scan_source_directory(
    root: &Path,
    ignore_system_junk: bool,
) -> Result<Vec<ScannedFileEntry>, VfsError> {
    if !root.exists() {
        return Err(VfsError::NotFound(root.to_path_buf()));
    }

    if root.is_file() {
        let meta = std::fs::metadata(root).map_err(|source| VfsError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let (mtime_unix_secs, mtime_nanos) =
            extract_mtime(&meta).map_err(|source| VfsError::Io {
                path: root.to_path_buf(),
                source,
            })?;
        let file_name = root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        return Ok(vec![ScannedFileEntry {
            abs_path: root.to_path_buf(),
            rel_path: file_name,
            size_bytes: meta.len(),
            mtime_unix_secs,
            mtime_nanos,
        }]);
    }

    let mut entries = Vec::new();
    let walker = WalkDir::new(root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            // Skip existing ASC MHL metadata directory when enumerating raw payload files
            if name == "ascmhl" {
                return false;
            }
            if ignore_system_junk && is_system_junk_entry(&name) {
                return false;
            }
            true
        });

    for item in walker {
        let entry = item?;
        if !entry.file_type().is_file() {
            continue;
        }
        let meta = entry.metadata()?;
        let rel = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(entry.path())
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");

        let (mtime_unix_secs, mtime_nanos) =
            extract_mtime(&meta).map_err(|source| VfsError::Io {
                path: entry.path().to_path_buf(),
                source,
            })?;
        entries.push(ScannedFileEntry {
            abs_path: entry.path().to_path_buf(),
            rel_path: rel,
            size_bytes: meta.len(),
            mtime_unix_secs,
            mtime_nanos,
        });
    }

    Ok(entries)
}

fn extract_mtime(meta: &std::fs::Metadata) -> std::io::Result<(i64, u32)> {
    system_time_to_unix_parts(meta.modified()?)
}

/// Lists mounted storage volumes with OS identification for the desktop UI & CLI.
pub fn list_mounted_volumes() -> Vec<VolumeInfo> {
    let mut volumes = mounted_volume_summaries();
    cloud_volume::identify_cloud_volumes(&mut volumes);
    system_volume::identify_system_volumes(&mut volumes);
    volumes
}

fn mounted_volume_summaries() -> Vec<VolumeInfo> {
    let disks = Disks::new_with_refreshed_list();
    disks
        .iter()
        .map(|d| VolumeInfo {
            name: d.name().to_string_lossy().to_string(),
            mount_point: d.mount_point().to_string_lossy().to_string(),
            file_system: d.file_system().to_string_lossy().to_string(),
            total_bytes: d.total_space(),
            available_bytes: d.available_space(),
            is_removable: d.is_removable(),
            is_read_only: d.is_read_only(),
            system_os: None,
            cloud_provider: None,
        })
        .collect()
}

/// Finds the best-matching volume (longest mount point prefix) for `target_path`.
/// Capacity prechecks omit OS probes so unrelated external disks need not be read.
pub fn volume_for_path(target_path: &Path) -> Option<VolumeInfo> {
    let canonical =
        std::fs::canonicalize(target_path).unwrap_or_else(|_| target_path.to_path_buf());
    let canonical_str = canonical.to_string_lossy();
    // Normalize Windows `\\?\` extended-length path prefix if present
    let normalized = canonical_str
        .strip_prefix(r"\\?\")
        .unwrap_or(&canonical_str);

    mounted_volume_summaries()
        .into_iter()
        .filter(|v| {
            #[cfg(windows)]
            {
                normalized
                    .to_ascii_lowercase()
                    .starts_with(&v.mount_point.to_ascii_lowercase())
            }
            #[cfg(not(windows))]
            {
                normalized.starts_with(&v.mount_point)
            }
        })
        .max_by_key(|v| v.mount_point.len())
}
