//! Conservative local-file publication. Unverified files never need their final name.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub volume_id: u64,
    pub file_id: u128,
    pub len: u64,
    /// Absolute distance from the Unix epoch; the default false sign preserves
    /// old JSON values and byte-for-byte serialization of post-epoch identities.
    pub modified_nanos: u128,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub modified_before_unix_epoch: bool,
}

impl FileIdentity {
    /// File/volume identity, not proof that its current content is unchanged.
    pub fn stable_key(&self) -> String {
        format!("{:016x}:{:032x}", self.volume_id, self.file_id)
    }

    pub fn has_same_modified_time(&self, other: &Self) -> bool {
        self.modified_nanos == other.modified_nanos
            && self.modified_before_unix_epoch == other.modified_before_unix_epoch
    }

    pub fn matches_unix_modified_time(&self, seconds: i64, nanos: u32) -> bool {
        if nanos >= 1_000_000_000 {
            return false;
        }
        let signed = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
        self.modified_before_unix_epoch == (signed < 0)
            && self.modified_nanos == signed.unsigned_abs()
    }

    pub fn modified_unix_parts(&self) -> io::Result<(i64, u32)> {
        let magnitude = i128::try_from(self.modified_nanos).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "identity timestamp magnitude is out of range",
            )
        })?;
        if self.modified_before_unix_epoch && magnitude == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "identity timestamp contains a negative zero",
            ));
        }
        let signed = if self.modified_before_unix_epoch {
            -magnitude
        } else {
            magnitude
        };
        let seconds = i64::try_from(signed.div_euclid(1_000_000_000)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "identity timestamp seconds are out of range",
            )
        })?;
        Ok((seconds, signed.rem_euclid(1_000_000_000) as u32))
    }
}

fn is_link(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

/// Refuse links/reparse points in the existing path, including directory ancestors.
pub fn reject_link_components(path: &Path) -> io::Result<()> {
    let absolute = std::path::absolute(path)?;
    let mut probe = PathBuf::new();
    for part in absolute.components() {
        if matches!(part, Component::ParentDir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "parent traversal is not allowed",
            ));
        }
        probe.push(part.as_os_str());
        // A verbatim drive prefix (\\\\?\\C:) is not a filesystem path until
        // RootDir has been appended. Querying the prefix alone fails on Windows.
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&probe) {
            Ok(meta) if is_link(&meta) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "links/reparse points are not supported for safe writes: {}",
                        probe.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn capture_file_identity(path: &Path) -> io::Result<FileIdentity> {
    reject_link_components(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0200_0000); // FILE_FLAG_BACKUP_SEMANTICS: directories too.
    }
    let file = options.open(path)?;
    identity_from_handle(&file)
}

/// Keep this guard across verification and publication. Windows denies other writers
/// while allowing reads and our handle-based rename. Unix permissions remain advisory.
pub fn protect_file_for_commit(path: &Path) -> io::Result<File> {
    reject_link_components(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options
            .access_mode(0x8000_0000 | 0x0001_0000)
            .share_mode(0x1 | 0x4);
    }
    options.open(path)
}

pub fn capture_open_file_identity(file: &File) -> io::Result<FileIdentity> {
    identity_from_handle(file)
}

/// Metadata generators overwrite their own files in place. Reject shared objects
/// so an existing artifact can never alias source media (or another backup).
pub fn reject_hardlinked_file(path: &Path) -> io::Result<()> {
    reject_link_components(path)?;
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !meta.is_file() {
        return Ok(());
    }
    #[cfg(windows)]
    let links = {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetFileInformationByHandle(handle: *mut c_void, info: *mut c_void) -> i32;
        }
        let file = File::open(path)?;
        // BY_HANDLE_FILE_INFORMATION is 13 DWORDs; nNumberOfLinks is DWORD 10.
        let mut info = [0u32; 13];
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr().cast()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        u64::from(info[10])
    };
    #[cfg(unix)]
    let links = {
        use std::os::unix::fs::MetadataExt;
        meta.nlink()
    };
    #[cfg(not(any(windows, unix)))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "artifact link identity unavailable",
    ));
    #[cfg(any(windows, unix))]
    if links != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to overwrite a shared artifact: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn identity_from_handle(file: &File) -> io::Result<FileIdentity> {
    let meta = file.metadata()?;
    let (modified_nanos, modified_before_unix_epoch) =
        match meta.modified()?.duration_since(UNIX_EPOCH) {
            Ok(duration) => (duration.as_nanos(), false),
            Err(before) => (before.duration().as_nanos(), true),
        };
    #[cfg(windows)]
    let (volume_id, file_id) = {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        #[derive(Default)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        #[repr(C)]
        #[derive(Default)]
        struct Info {
            attributes: u32,
            creation: FileTime,
            access: FileTime,
            write: FileTime,
            volume: u32,
            size_high: u32,
            size_low: u32,
            links: u32,
            index_high: u32,
            index_low: u32,
        }
        #[repr(C)]
        #[derive(Default)]
        struct IdInfo {
            volume: u64,
            id: [u8; 16],
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetFileInformationByHandle(handle: *mut c_void, info: *mut c_void) -> i32;
            fn GetFileInformationByHandleEx(
                handle: *mut c_void,
                class: i32,
                info: *mut c_void,
                size: u32,
            ) -> i32;
            fn GetVolumeInformationByHandleW(
                handle: *mut c_void,
                volume: *mut u16,
                volume_len: u32,
                serial: *mut u32,
                max_component: *mut u32,
                flags: *mut u32,
                fs_name: *mut u16,
                fs_len: u32,
            ) -> i32;
        }
        let mut id = IdInfo::default();
        // FileIdInfo provides 128-bit IDs, including ReFS. The legacy API alone
        // cannot establish a unique identity on ReFS.
        let extended = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                18,
                (&mut id as *mut IdInfo).cast(),
                std::mem::size_of::<IdInfo>() as u32,
            )
        };
        if extended != 0 {
            (id.volume, u128::from_le_bytes(id.id))
        } else {
            let mut fs_name = [0u16; 32];
            let known_fs = unsafe {
                GetVolumeInformationByHandleW(
                    file.as_raw_handle(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    fs_name.as_mut_ptr(),
                    fs_name.len() as u32,
                )
            };
            let fs_name = String::from_utf16_lossy(
                &fs_name[..fs_name
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(fs_name.len())],
            );
            if known_fs == 0
                || !["NTFS", "FAT", "FAT32", "exFAT"]
                    .iter()
                    .any(|name| fs_name.eq_ignore_ascii_case(name))
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "filesystem cannot provide a reliable file identity",
                ));
            }
            let mut info = Info::default();
            // SAFETY: the handle is live and Info matches BY_HANDLE_FILE_INFORMATION.
            if unsafe {
                GetFileInformationByHandle(file.as_raw_handle(), (&mut info as *mut Info).cast())
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            (
                info.volume as u64,
                ((info.index_high as u128) << 32) | info.index_low as u128,
            )
        }
    };
    #[cfg(unix)]
    let (volume_id, file_id) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino() as u128)
    };
    #[cfg(not(any(windows, unix)))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "stable file identity unavailable",
    ));
    #[cfg(any(windows, unix))]
    Ok(FileIdentity {
        volume_id,
        file_id,
        len: meta.len(),
        modified_nanos,
        modified_before_unix_epoch,
    })
}

/// Resolve an output that may not yet exist through its actual existing ancestor.
pub fn canonicalize_with_missing(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    if absolute
        .components()
        .any(|p| matches!(p, Component::ParentDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "parent traversal is not allowed",
        ));
    }
    let mut existing = absolute.as_path();
    let mut suffix = Vec::new();
    loop {
        match fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                suffix.push(
                    existing
                        .file_name()
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::NotFound, "no existing ancestor")
                        })?
                        .to_os_string(),
                );
                existing = existing.parent().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "no existing ancestor")
                })?;
            }
            Err(e) => return Err(e),
        }
    }
    let mut resolved = fs::canonicalize(existing)?;
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

fn comparable(path: &Path) -> String {
    let value = path.to_string_lossy().replace('\\', "/");
    let value = value.trim_end_matches('/');
    if cfg!(windows) {
        value.to_lowercase()
    } else {
        value.to_owned()
    }
}

fn contains(root: &Path, child: &Path) -> bool {
    let root = comparable(root);
    let child = comparable(child);
    root == child || child.starts_with(&(root + "/"))
}

pub fn validate_destination_path(
    source: &Path,
    destination_root: &Path,
    final_path: &Path,
) -> io::Result<()> {
    reject_link_components(source)?;
    reject_link_components(destination_root)?;
    reject_link_components(final_path)?;
    let src = canonicalize_with_missing(source)?;
    let root = canonicalize_with_missing(destination_root)?;
    let target = canonicalize_with_missing(final_path)?;
    if !contains(&root, &target)
        || contains(&src, &target)
        || (source.is_dir() && contains(&target, &src))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "unsafe or overlapping destination: {}",
                final_path.display()
            ),
        ));
    }
    if final_path.exists() && source.is_file() {
        let a = capture_file_identity(source)?;
        let b = capture_file_identity(final_path)?;
        if a.stable_key() == b.stable_key() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source and destination are the same file",
            ));
        }
    }
    Ok(())
}

fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    // Payload sync precedes handle-based publication on Windows. Recovery always
    // revalidates the namespace; this does not claim hardware power-loss immunity.
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Atomic no-clobber publication; an existing destination is never replaced.
pub fn commit_new_file_no_replace(temp: &Path, final_path: &Path) -> io::Result<()> {
    let guard = protect_file_for_commit(temp)?;
    commit_new_file_no_replace_guarded(temp, final_path, &guard)
}

pub fn commit_new_file_no_replace_guarded(
    temp: &Path,
    final_path: &Path,
    guard: &File,
) -> io::Result<()> {
    reject_link_components(temp)?;
    reject_link_components(final_path)?;
    if canonicalize_with_missing(
        temp.parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing temp parent"))?,
    )? != canonicalize_with_missing(final_path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "missing destination parent")
    })?)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "publication requires sibling files",
        ));
    }
    if !fs::symlink_metadata(temp)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "temporary payload must be a regular file",
        ));
    }
    if capture_file_identity(temp)? != identity_from_handle(guard)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "temporary path no longer names the verified file",
        ));
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        struct RenameInfo {
            replace: u32,
            root: *mut c_void,
            length: u32,
            name: [u16; 1],
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn SetFileInformationByHandle(
                handle: *mut c_void,
                class: i32,
                info: *const c_void,
                size: u32,
            ) -> i32;
        }
        let absolute = canonicalize_with_missing(final_path)?;
        let name: Vec<u16> = absolute.as_os_str().encode_wide().collect();
        let offset = std::mem::offset_of!(RenameInfo, name);
        // The API describes FileName as NUL-terminated even though FileNameLength
        // excludes it. Keep an explicit zero terminator inside the supplied buffer.
        let bytes = offset + (name.len() + 1) * 2;
        let mut storage = vec![0u64; bytes.div_ceil(8).max(3)];
        let info = storage.as_mut_ptr().cast::<RenameInfo>();
        // SAFETY: u64 backing storage has the required alignment and enough bytes
        // for FILE_RENAME_INFO's variable-length UTF-16 name. ReplaceIfExists=FALSE.
        unsafe {
            (*info).replace = 0;
            (*info).root = std::ptr::null_mut();
            (*info).length = (name.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (info.cast::<u8>()).add(offset).cast::<u16>(),
                name.len(),
            );
        }
        if unsafe {
            SetFileInformationByHandle(guard.as_raw_handle(), 3, info.cast(), bytes as u32)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(unix)]
    {
        // hard_link is atomic and fails if the name already exists. Unsupported filesystems
        // fail closed instead of degrading to a racy exists()+rename().
        fs::hard_link(temp, final_path)?;
        sync_parent(final_path)?;
        fs::remove_file(temp)?;
    }
    #[cfg(not(any(windows, unix)))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic no-replace publication unavailable",
    ));
    if capture_file_identity(final_path)? != identity_from_handle(guard)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "published file identity changed",
        ));
    }
    sync_parent(final_path)
}

static BACKUP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn remove_guarded_file(path: &Path, guard: &File) -> io::Result<()> {
    if capture_file_identity(path)? != identity_from_handle(guard)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "recovery path no longer names the owned file",
        ));
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn SetFileInformationByHandle(
                handle: *mut c_void,
                class: i32,
                info: *const c_void,
                size: u32,
            ) -> i32;
        }
        // FILE_DISPOSITION_INFO targets the owned handle, so a concurrent path
        // replacement cannot make cleanup delete somebody else's new file.
        let delete: u8 = 1;
        if unsafe {
            SetFileInformationByHandle(guard.as_raw_handle(), 4, (&delete as *const u8).cast(), 1)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    fs::remove_file(path)
}

/// Explicit replacement, retaining the old file until the new verified payload is published.
/// Changes detected before publication are rejected. If rollback is obstructed, old content is retained
/// under a unique recovery filename included in the error, never silently deleted.
pub fn commit_replace_if_unchanged(
    temp: &Path,
    final_path: &Path,
    expected: &FileIdentity,
) -> io::Result<()> {
    let guard = protect_file_for_commit(temp)?;
    commit_replace_if_unchanged_guarded(temp, final_path, expected, &guard)
}

pub fn commit_replace_if_unchanged_guarded(
    temp: &Path,
    final_path: &Path,
    expected: &FileIdentity,
    guard: &File,
) -> io::Result<()> {
    let old_guard = protect_file_for_commit(final_path)?;
    if identity_from_handle(&old_guard)? != *expected
        || capture_file_identity(final_path)? != *expected
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination changed before replacement",
        ));
    }
    if final_path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing filename",
        ));
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let backup = final_path.with_file_name(format!(
        ".koalacopy.{}.{}.{}.recovery",
        std::process::id(),
        nonce,
        BACKUP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    commit_new_file_no_replace_guarded(final_path, &backup, &old_guard)?;
    let operation = (|| {
        // FAT-family file IDs can change on rename. Compare with the still-open
        // original handle after the move, not an obsolete pre-rename ID.
        if capture_file_identity(&backup)? != identity_from_handle(&old_guard)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination changed during replacement",
            ));
        }
        commit_new_file_no_replace_guarded(temp, final_path, guard)
    })();
    if let Err(error) = operation {
        return match commit_new_file_no_replace_guarded(&backup, final_path, &old_guard) {
            Ok(()) => Err(error),
            Err(rollback) => Err(io::Error::other(format!(
                "{error}; original retained at '{}'; rollback: {rollback}",
                backup.display()
            ))),
        };
    }
    // New payload and its name are committed before the authorized old file is removed.
    // A cleanup failure leaves a recovery copy; it must not trigger re-copy/overwrite.
    if let Err(error) = remove_guarded_file(&backup, &old_guard) {
        tracing::warn!(path = %backup.display(), %error, "published replacement; recovery copy retained");
    }
    sync_parent(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_positive_identity_json_stays_byte_identical_and_negative_sign_is_distinct() {
        let legacy = r#"{"volume_id":1,"file_id":2,"len":3,"modified_nanos":100}"#;
        let positive: FileIdentity = serde_json::from_str(legacy).unwrap();
        assert!(!positive.modified_before_unix_epoch);
        assert_eq!(serde_json::to_string(&positive).unwrap(), legacy);
        let mut negative = positive.clone();
        negative.modified_before_unix_epoch = true;
        assert_ne!(positive, negative);
        assert!(!positive.has_same_modified_time(&negative));
        assert!(positive.matches_unix_modified_time(0, 100));
        assert!(negative.matches_unix_modified_time(-1, 999_999_900));
        assert!(!negative.matches_unix_modified_time(0, 100));
        assert_eq!(
            negative,
            serde_json::from_str::<FileIdentity>(&serde_json::to_string(&negative).unwrap())
                .unwrap()
        );
    }

    #[cfg(windows)]
    #[test]
    fn pre_epoch_ntfs_file_and_directory_identity_preserve_signed_precision() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir().unwrap();
        let payload = root.path().join("pre-epoch.bin");
        fs::write(&payload, b"original bytes").unwrap();
        let early = crate::system_time_from_unix_parts(-11_644_473_600, 100).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&payload)
            .unwrap()
            .set_modified(early)
            .unwrap();
        let directory = OpenOptions::new()
            .access_mode(0x180)
            .share_mode(7)
            .custom_flags(0x0200_0000)
            .open(root.path())
            .unwrap();
        directory.set_modified(early).unwrap();
        for path in [root.path(), payload.as_path()] {
            let captured = capture_file_identity(path).unwrap();
            assert!(captured.modified_before_unix_epoch);
            assert!(captured.matches_unix_modified_time(-11_644_473_600, 100));
            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), early);
        }
        let files = crate::scan_source_directory(root.path(), false).unwrap();
        assert_eq!(
            (files[0].mtime_unix_secs, files[0].mtime_nanos),
            (-11_644_473_600, 100)
        );
        let inventory = crate::scan_source_inventory(root.path(), false);
        assert!(inventory.errors.is_empty());
        assert_eq!(
            (
                inventory.files[0].mtime_unix_secs,
                inventory.files[0].mtime_nanos
            ),
            (-11_644_473_600, 100)
        );
        let near_epoch = crate::system_time_from_unix_parts(-1, 999_999_900).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&payload)
            .unwrap()
            .set_modified(near_epoch)
            .unwrap();
        assert!(capture_file_identity(&payload)
            .unwrap()
            .matches_unix_modified_time(-1, 999_999_900));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "explicit read-only probe of the authorized E source card"]
    fn pre_epoch_source_card_identity_probe_is_read_only() {
        let files = crate::scan_source_directory(Path::new(r"E:\"), true).unwrap();
        let early: Vec<_> = files
            .iter()
            .filter(|file| file.mtime_unix_secs < 0)
            .collect();
        assert_eq!(early.len(), 1);
        for file in early {
            let captured = capture_file_identity(&file.abs_path).unwrap();
            assert!(captured.matches_unix_modified_time(file.mtime_unix_secs, file.mtime_nanos));
            assert!(captured.modified_before_unix_epoch);
            assert_eq!(
                (file.size_bytes, file.mtime_unix_secs, file.mtime_nanos),
                (0, -11_644_473_600, 0)
            );
            let restored: FileIdentity =
                serde_json::from_str(&serde_json::to_string(&captured).unwrap()).unwrap();
            assert_eq!(captured, restored);
        }
        eprintln!("read-only source probe: {} payloads; one zero-byte 1601 timestamp captured and serialized without naming it",files.len());
    }

    #[test]
    fn publication_never_overwrites_a_destination_created_after_preflight() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        let dest = dir.path().join("clip");
        fs::write(&part, b"verified new").unwrap();
        fs::write(&dest, b"external file").unwrap();
        assert!(commit_new_file_no_replace(&part, &dest).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"external file");
        assert_eq!(fs::read(&part).unwrap(), b"verified new");
    }

    #[test]
    fn explicit_replacement_rejects_changed_identity_and_keeps_old_content() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        let dest = dir.path().join("clip");
        fs::write(&dest, b"old").unwrap();
        let expected = capture_file_identity(&dest).unwrap();
        fs::rename(&dest, dir.path().join("moved")).unwrap();
        fs::write(&dest, b"external").unwrap();
        fs::write(&part, b"new").unwrap();
        assert!(commit_replace_if_unchanged(&part, &dest, &expected).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"external");
        assert!(part.exists());
    }

    #[test]
    fn explicit_replacement_publishes_verified_payload_and_cleans_owned_backup() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        let dest = dir.path().join("clip");
        fs::write(&dest, b"old").unwrap();
        let expected = capture_file_identity(&dest).unwrap();
        fs::write(&part, b"new verified").unwrap();
        commit_replace_if_unchanged(&part, &dest, &expected).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new verified");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_replacement_restores_the_original_without_inventing_success() {
        let dir = tempfile::tempdir().unwrap();
        let missing_part = dir.path().join("missing-part");
        let dest = dir.path().join("clip");
        fs::write(&dest, b"old verified copy").unwrap();
        let expected = capture_file_identity(&dest).unwrap();
        assert!(commit_replace_if_unchanged(&missing_part, &dest, &expected).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"old verified copy");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn overlap_and_hardlink_aliases_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("card");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("clip"), b"source").unwrap();
        assert!(
            validate_destination_path(&src, &src.join("backup"), &src.join("backup/clip")).is_err()
        );
        let alias = dir.path().join("alias");
        fs::hard_link(src.join("clip"), &alias).unwrap();
        assert!(validate_destination_path(&src.join("clip"), dir.path(), &alias).is_err());
    }

    #[test]
    fn missing_output_resolves_through_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("not-created/clip");
        assert_eq!(
            canonicalize_with_missing(&target).unwrap(),
            dir.path().canonicalize().unwrap().join("not-created/clip")
        );
    }

    #[test]
    fn guarded_publication_rejects_a_replaced_temporary_path() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        let moved = dir.path().join("moved");
        let dest = dir.path().join("clip");
        fs::write(&part, b"verified payload").unwrap();
        let guard = protect_file_for_commit(&part).unwrap();
        fs::rename(&part, &moved).unwrap();
        fs::write(&part, b"unverified replacement").unwrap();
        assert!(commit_new_file_no_replace_guarded(&part, &dest, &guard).is_err());
        assert!(!dest.exists());
        assert_eq!(fs::read(&moved).unwrap(), b"verified payload");
        assert_eq!(fs::read(&part).unwrap(), b"unverified replacement");
    }

    #[test]
    fn recovery_cleanup_rejects_an_unowned_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let recovery = dir.path().join("recovery");
        let moved = dir.path().join("moved");
        fs::write(&recovery, b"original").unwrap();
        let guard = protect_file_for_commit(&recovery).unwrap();
        fs::rename(&recovery, &moved).unwrap();
        fs::write(&recovery, b"unrelated new file").unwrap();
        assert!(remove_guarded_file(&recovery, &guard).is_err());
        assert_eq!(fs::read(&recovery).unwrap(), b"unrelated new file");
        assert_eq!(fs::read(&moved).unwrap(), b"original");
    }

    #[cfg(windows)]
    #[test]
    fn verification_guard_denies_other_writers() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        fs::write(&part, b"verified payload").unwrap();
        let guard = protect_file_for_commit(&part).unwrap();
        assert!(OpenOptions::new().write(true).open(&part).is_err());
        drop(guard);
        assert!(OpenOptions::new().write(true).open(&part).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn publication_supports_extended_length_windows_paths() {
        let dir = tempfile::tempdir().unwrap();
        let mut parent = dir.path().canonicalize().unwrap();
        for n in 0..7 {
            parent.push(format!("nested-{n}-abcdefghijklmnopqrstuvwxyz0123456789"));
        }
        fs::create_dir_all(&parent).unwrap();
        let part = parent.join("part");
        let dest = parent.join("clip");
        fs::write(&part, b"verified payload").unwrap();
        commit_new_file_no_replace(&part, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"verified payload");
    }
}
