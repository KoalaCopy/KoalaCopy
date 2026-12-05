//! Auditable inventory: unsupported entries and unreadable directories are never
//! silently omitted. Exclusions are recorded before any format eligibility decision.
use crate::{extract_mtime, is_system_junk_entry, reject_link_components, ScannedFileEntry};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryExclusion {
    pub relative_path: String,
    pub rule: String,
}

#[derive(Clone, Debug, Default)]
pub struct SourceInventory {
    pub files: Vec<ScannedFileEntry>,
    pub exclusions: Vec<InventoryExclusion>,
    pub errors: Vec<String>,
    pub safety_issues: Vec<String>,
}

pub fn scan_source_inventory(root: &Path, ignore_system_junk: bool) -> SourceInventory {
    let mut result = SourceInventory::default();
    if let Err(error) = reject_link_components(root) {
        result.errors.push(format!("{}: {error}", root.display()));
        return result;
    }
    #[cfg(windows)]
    let enumerate_streams = match windows_streams::file_system(root) {
        Ok(name) if matches!(name.as_str(), "NTFS" | "REFS") => true,
        Ok(name) if matches!(name.as_str(), "FAT" | "FAT32" | "EXFAT") => false,
        Ok(name) => {
            result.safety_issues.push(format!(
                "unproven alternate-stream semantics for filesystem {name}"
            ));
            false
        }
        Err(error) => {
            result.safety_issues.push(format!(
                "cannot prove source filesystem stream semantics: {error}"
            ));
            false
        }
    };
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let relative = if path == root && root.is_file() {
            path.file_name().map(PathBuf::from).unwrap_or_default()
        } else {
            path.strip_prefix(root).unwrap_or(&path).to_path_buf()
        };
        let Some(relative) = relative.to_str().map(|name| name.replace('\\', "/")) else {
            result
                .errors
                .push(format!("unsupported non-Unicode name: {}", path.display()));
            continue;
        };
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                result.errors.push(format!("{}: {error}", path.display()));
                continue;
            }
        };
        let mut reparse = metadata.file_type().is_symlink();
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            reparse |= metadata.file_attributes() & 0x400 != 0;
        }
        if reparse {
            result.errors.push(format!(
                "unsupported link/reparse point: {}",
                path.display()
            ));
            continue;
        }
        #[cfg(windows)]
        if enumerate_streams {
            match windows_streams::named_streams(&path) {
                Ok(streams) => {
                    for stream in streams {
                        result.safety_issues.push(format!(
                            "uncopied alternate data stream: {relative}{stream}"
                        ));
                    }
                }
                Err(error) => result.safety_issues.push(format!(
                    "cannot enumerate all data streams for {relative}: {error}"
                )),
            }
        }
        if path != root {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            let mhl_name = if cfg!(windows) {
                name.eq_ignore_ascii_case("ascmhl")
            } else {
                name == "ascmhl"
            };
            let root_metadata = mhl_name && metadata.is_dir() && path.parent() == Some(root);
            if mhl_name && metadata.is_dir() && !root_metadata {
                result.safety_issues.push(format!(
                    "nested ASC MHL directory has unproven scope: {relative}"
                ));
            }
            let unowned_temporary = crate::is_application_temporary_entry(name);
            if unowned_temporary {
                result.safety_issues.push(format!(
                    "unowned application/recovery entry must not be silently discarded: {relative}"
                ));
            }
            if crate::is_application_report_entry(name) {
                result.safety_issues.push(format!(
                    "application report directory ownership is unproven: {relative}"
                ));
            }
            let rule = if root_metadata {
                Some("root_asc_mhl_history_requires_strict_validation")
            } else if ignore_system_junk && !unowned_temporary && is_system_junk_entry(name) {
                Some("declared_os_or_application_metadata")
            } else {
                None
            };
            if let Some(rule) = rule {
                result.exclusions.push(InventoryExclusion {
                    relative_path: relative,
                    rule: rule.into(),
                });
                continue;
            }
        }
        if metadata.is_file() {
            let (mtime_unix_secs, mtime_nanos) = match extract_mtime(&metadata) {
                Ok(value) => value,
                Err(error) => {
                    result.errors.push(format!(
                        "{}: cannot read modification time: {error}",
                        path.display()
                    ));
                    continue;
                }
            };
            result.files.push(ScannedFileEntry {
                abs_path: path,
                rel_path: relative,
                size_bytes: metadata.len(),
                mtime_unix_secs,
                mtime_nanos,
            });
        } else if metadata.is_dir() {
            match fs::read_dir(&path) {
                Ok(children) => {
                    for child in children {
                        match child {
                            Ok(child) => pending.push(child.path()),
                            Err(error) => {
                                result.errors.push(format!("{}: {error}", path.display()))
                            }
                        }
                    }
                }
                Err(error) => result.errors.push(format!("{}: {error}", path.display())),
            }
        } else {
            result
                .errors
                .push(format!("unsupported filesystem entry: {}", path.display()));
        }
    }
    result
        .files
        .sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    result
        .exclusions
        .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    result.errors.sort();
    result.safety_issues.sort();
    result
}

#[cfg(windows)]
mod windows_streams {
    use std::{io, os::windows::ffi::OsStrExt, path::Path};
    use windows_sys::Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::*,
    };
    struct Search(HANDLE);
    impl Drop for Search {
        fn drop(&mut self) {
            unsafe {
                FindClose(self.0);
            }
        }
    }
    pub(super) fn file_system(path: &Path) -> io::Result<String> {
        let absolute = std::path::absolute(path)?;
        let wide = absolute
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut root = vec![0u16; 32768];
        let mut name = [0u16; 128];
        if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(String::from_utf16_lossy(
            &name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())],
        )
        .to_ascii_uppercase())
    }
    pub(super) fn named_streams(path: &Path) -> io::Result<Vec<String>> {
        let absolute = std::path::absolute(path)?;
        let wide = absolute
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut data = WIN32_FIND_STREAM_DATA::default();
        let handle = unsafe {
            FindFirstStreamW(
                wide.as_ptr(),
                FindStreamInfoStandard,
                (&mut data as *mut WIN32_FIND_STREAM_DATA).cast(),
                0,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(38) {
                Ok(Vec::new())
            } else {
                Err(error)
            };
        }
        let _guard = Search(handle);
        let mut streams = Vec::new();
        let mut count = 0;
        loop {
            let end = data
                .cStreamName
                .iter()
                .position(|c| *c == 0)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "unterminated stream name")
                })?;
            let name = String::from_utf16(&data.cStreamName[..end])
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid stream name"))?;
            if !name.eq_ignore_ascii_case("::$DATA") {
                streams.push(name);
            }
            count += 1;
            if count > 65536 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unbounded stream inventory",
                ));
            }
            if unsafe { FindNextStreamW(handle, (&mut data as *mut WIN32_FIND_STREAM_DATA).cast()) }
                == 0
            {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(38) {
                    return Err(error);
                }
                break;
            }
        }
        streams.sort();
        Ok(streams)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_exclusions_and_never_calls_missing_scope_complete() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("DCIM")).unwrap();
        fs::write(root.path().join("DCIM/clip.raw"), b"media").unwrap();
        fs::create_dir(root.path().join("ascmhl")).unwrap();
        fs::write(root.path().join(".DS_Store"), b"metadata").unwrap();
        let inventory = scan_source_inventory(root.path(), true);
        assert!(inventory.errors.is_empty());
        assert_eq!(inventory.files.len(), 1);
        assert_eq!(inventory.exclusions.len(), 2);
        assert!(!scan_source_inventory(&root.path().join("missing"), true)
            .errors
            .is_empty());
    }
    #[cfg(unix)]
    #[test]
    fn symlink_named_like_excluded_metadata_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("missing", root.path().join("ascmhl")).unwrap();
        let inventory = scan_source_inventory(root.path(), true);
        assert_eq!(inventory.errors.len(), 1);
        assert!(inventory.exclusions.is_empty());
    }
    #[test]
    fn unknown_recovery_files_and_nested_history_cannot_be_silently_omitted() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("ascmhl"), b"ordinary file").unwrap();
        fs::write(
            root.path().join(".koalacopy.unknown.recovery"),
            b"original media",
        )
        .unwrap();
        fs::create_dir_all(root.path().join("nested/ascmhl")).unwrap();
        fs::write(
            root.path().join("nested/ascmhl/clip.raw"),
            b"not automatically metadata",
        )
        .unwrap();
        let inventory = scan_source_inventory(root.path(), true);
        assert_eq!(inventory.files.len(), 3);
        assert!(inventory.exclusions.is_empty());
        assert_eq!(inventory.safety_issues.len(), 2);
    }

    #[test]
    fn unowned_temporaries_and_report_directories_remain_visible_to_safety_checks() {
        let root = tempfile::tempdir().unwrap();
        let temporary_names = [
            ".koalacopy.pending.part",
            ".koalacopy.pending.recovery",
            ".koalacopy-report.pending.part",
        ];
        for name in temporary_names {
            fs::write(root.path().join(name), b"unowned data").unwrap();
        }
        let report_directory = "_KOALACOPY_REPORTS";
        fs::create_dir(root.path().join(report_directory)).unwrap();
        fs::write(root.path().join(report_directory).join("offload.html"), b"report").unwrap();
        fs::write(root.path().join("clip.raw"), b"media").unwrap();

        for ignore_system_junk in [false, true] {
            let inventory = scan_source_inventory(root.path(), ignore_system_junk);
            assert!(inventory.errors.is_empty());
            assert_eq!(inventory.safety_issues.len(), 4);
            assert_eq!(
                inventory.exclusions.len(),
                if ignore_system_junk { 1 } else { 0 }
            );
            assert_eq!(
                inventory.files.len(),
                if ignore_system_junk { 4 } else { 5 }
            );
            for name in temporary_names {
                assert!(inventory.files.iter().any(|file| file.rel_path == name));
                assert!(inventory.safety_issues.iter().any(|issue| {
                    issue.contains("must not be silently discarded") && issue.contains(name)
                }));
            }
            assert!(inventory.safety_issues.iter().any(|issue| {
                issue.contains("report directory ownership is unproven")
                    && issue.contains(report_directory)
            }));
        }
    }
    #[cfg(windows)]
    #[test]
    fn excluded_looking_junction_is_reported_instead_of_followed_or_skipped() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        fs::write(external.path().join("original.raw"), b"outside source").unwrap();
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.path().join("ascmhl"))
            .arg(external.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let inventory = scan_source_inventory(root.path(), true);
        assert_eq!(inventory.errors.len(), 1);
        assert!(inventory.files.is_empty());
        assert!(inventory.exclusions.is_empty());
    }
    #[cfg(windows)]
    #[test]
    fn ntfs_file_and_directory_ads_are_reported_as_uncopied_scope() {
        let root = tempfile::tempdir().unwrap();
        if windows_streams::file_system(root.path()).unwrap() != "NTFS" {
            return;
        }
        let file = root.path().join("clip.raw");
        fs::write(&file, b"main payload").unwrap();
        fs::write(format!("{}:extra", file.display()), b"additional user data").unwrap();
        fs::create_dir(root.path().join("directory")).unwrap();
        fs::write(
            format!("{}:directory-data", root.path().join("directory").display()),
            b"directory data",
        )
        .unwrap();
        let inventory = scan_source_inventory(root.path(), true);
        assert!(inventory.errors.is_empty());
        assert_eq!(inventory.files.len(), 1);
        assert!(inventory
            .safety_issues
            .iter()
            .any(|issue| issue.contains("clip.raw:extra:$DATA")));
        assert!(inventory
            .safety_issues
            .iter()
            .any(|issue| issue.contains("directory:directory-data:$DATA")));
        assert_eq!(fs::read(file).unwrap(), b"main payload");
    }
}
