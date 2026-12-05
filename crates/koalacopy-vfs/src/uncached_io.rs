use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use koalacopy_hash::{HashAlgorithm, HashDigestMap, HashError, MultiHasher};
use thiserror::Error;

use crate::buffer_pool::{AlignedBuffer, PAGE_ALIGNMENT};

#[derive(Debug, Error)]
pub enum UncachedIoError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("hash configuration error: {0}")]
    Hash(#[from] HashError),
}

/// Result of a destination read-back pass, including the actual OS cache policy.
#[derive(Clone, Debug)]
pub struct ReadbackResult {
    pub bytes_read: u64,
    pub digests: HashDigestMap,
    /// Whether the platform cache policy was accepted. `cache_method` identifies
    /// strict bypass versus advisory eviction; buffered fallback reports false.
    pub cache_bypassed: bool,
    pub cache_method: &'static str,
}

/// Requests durable flushing of dirty OS buffers (`F_FULLFSYNC` on Apple,
/// `FlushFileBuffers` on Windows, `sync_all` + `POSIX_FADV_DONTNEED` on Linux/Android).
pub fn sync_file_physical(file: &File) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: `file.as_raw_fd()` is a valid open file descriptor.
        let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) };
        if rc == 0 {
            return Ok(());
        }
        // Fallback for filesystems that do not implement F_FULLFSYNC (e.g. certain network mounts)
        file.sync_all()
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        file.sync_all()?;
        // Evict newly written dirty pages from page cache so subsequent read-back hits hardware.
        // SAFETY: `posix_fadvise` is advisory and safe on any valid open fd.
        unsafe {
            let _ = libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
        Ok(())
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        file.sync_all()
    }
}

/// Computes destination checksums using the platform cache policy where supported.
/// The result reports buffered fallback; no cache policy proves hardware durability.
pub fn compute_readback_hashes(
    path: &Path,
    algorithms: &[HashAlgorithm],
    chunk_size: usize,
) -> Result<ReadbackResult, UncachedIoError> {
    compute_readback_hashes_with_progress(path, algorithms, chunk_size, |_| {})
}

/// Streaming variant of `compute_readback_hashes` that invokes `on_chunk_bytes` on every read
/// slice so multi-gigabyte video verifications report smooth real-time progress.
pub fn compute_readback_hashes_with_progress<F>(
    path: &Path,
    algorithms: &[HashAlgorithm],
    chunk_size: usize,
    on_chunk_bytes: F,
) -> Result<ReadbackResult, UncachedIoError>
where
    F: FnMut(usize),
{
    compute_readback_hashes_with_control(path, algorithms, chunk_size, on_chunk_bytes, || false)
}

pub fn compute_readback_hashes_with_control<F, C>(
    path: &Path,
    algorithms: &[HashAlgorithm],
    chunk_size: usize,
    mut on_chunk_bytes: F,
    mut should_cancel: C,
) -> Result<ReadbackResult, UncachedIoError>
where
    F: FnMut(usize),
    C: FnMut() -> bool,
{
    let cancelled = || io::Error::new(io::ErrorKind::Interrupted, "read-back cancelled");
    if should_cancel() {
        return Err(cancelled().into());
    }
    let identity_before = crate::capture_file_identity(path)?;
    let expected_len = identity_before.len;
    let (mut file, cache_bypassed, requires_sector_aligned_reads) = open_for_readback(path)?;
    if crate::capture_open_file_identity(&file)? != identity_before {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "read-back path changed while opening the file",
        )
        .into());
    }

    let mut buf = AlignedBuffer::new(chunk_size.max(PAGE_ALIGNMENT * 16));
    let mut hasher = MultiHasher::new(algorithms)?;
    let mut total_read: u64 = 0;

    loop {
        if should_cancel() {
            return Err(cancelled().into());
        }
        let n = file.read(buf.as_mut_capacity_slice())?;
        if n == 0 {
            break;
        }

        // On Windows `FILE_FLAG_NO_BUFFERING`, `ReadFile` returns exact remaining file bytes on
        // modern NTFS/exFAT, or up to sector-rounded bytes on legacy drivers; clamp safely.
        let remaining = expected_len.saturating_sub(total_read) as usize;
        let valid_bytes = if requires_sector_aligned_reads {
            n.min(remaining)
        } else {
            n
        };

        if valid_bytes > 0 {
            hasher.update(&buf.as_mut_capacity_slice()[..valid_bytes]);
            total_read += valid_bytes as u64;
            on_chunk_bytes(valid_bytes);
        }

        if requires_sector_aligned_reads && total_read >= expected_len {
            break;
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        unsafe {
            let _ = libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
    }

    if should_cancel() {
        return Err(cancelled().into());
    }
    if total_read != expected_len
        || crate::capture_file_identity(path)? != identity_before
        || crate::capture_open_file_identity(&file)? != identity_before
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "file changed or was truncated during read-back: {}",
                path.display()
            ),
        )
        .into());
    }

    Ok(ReadbackResult {
        bytes_read: total_read,
        digests: hasher.finalize(),
        cache_bypassed,
        cache_method: readback_cache_method(cache_bypassed),
    })
}

pub fn readback_cache_method(bypassed: bool) -> &'static str {
    if !bypassed {
        return "buffered_readback";
    }
    #[cfg(windows)]
    {
        "windows_no_buffering"
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        "apple_f_nocache"
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        "posix_fadvise_dontneed_advisory"
    }
    #[cfg(not(any(
        windows,
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        "buffered_readback"
    }
}

fn open_for_readback(path: &Path) -> io::Result<(File, bool, bool)> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

        match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN)
            .open(path)
        {
            Ok(f) => Ok((f, true, true)),
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "FILE_FLAG_NO_BUFFERING rejected by volume driver; falling back to buffered sequential scan"
                );
                let f = OpenOptions::new()
                    .read(true)
                    .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
                    .open(path)?;
                Ok((f, false, false))
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::os::fd::AsRawFd;
        let f = OpenOptions::new().read(true).open(path)?;
        // SAFETY: valid open fd; F_NOCACHE disables unified buffer caching for this descriptor.
        let rc = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) };
        Ok((f, rc != -1, false))
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let f = OpenOptions::new().read(true).open(path)?;
        // SAFETY: advisory cache eviction before reading from block device.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        Ok((f, rc == 0, false))
    }

    #[cfg(not(any(
        windows,
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        let f = OpenOptions::new().read(true).open(path)?;
        Ok((f, false, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koalacopy_hash::hash_bytes;
    use std::io::Write;

    #[test]
    fn uncached_readback_handles_unaligned_tail_sizes_accurately() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("clip_unaligned_7777b.mov");

        // 7777 bytes intentionally crosses one 4096-byte page boundary with a non-aligned tail.
        let payload: Vec<u8> = (0..7777).map(|i| ((i * 31 + 7) % 251) as u8).collect();
        {
            let mut f = File::create(&file_path).unwrap();
            f.write_all(&payload).unwrap();
            sync_file_physical(&f).unwrap();
        }

        let algs = [HashAlgorithm::Xxh3, HashAlgorithm::Sha256];
        let expected = hash_bytes(&payload, &algs).unwrap();
        let actual = compute_readback_hashes(&file_path, &algs, 4096).unwrap();

        assert_eq!(actual.bytes_read, 7777);
        assert_eq!(actual.digests, expected);
    }

    #[test]
    fn readback_detects_a_file_growing_after_the_initial_length_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("growing.bin");
        std::fs::write(&path, vec![7; 256 * 1024]).unwrap();
        let mut changed = false;
        let result =
            compute_readback_hashes_with_progress(&path, &[HashAlgorithm::Xxh3], 65536, |_| {
                if !changed {
                    changed = true;
                    let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
                    writer.write_all(b"unverified extra bytes").unwrap();
                    writer.sync_all().unwrap();
                }
            });
        assert!(result.is_err());
    }

    #[test]
    fn cache_policy_names_distinguish_buffered_fallback() {
        assert_eq!(readback_cache_method(false), "buffered_readback");
        #[cfg(windows)]
        assert_eq!(readback_cache_method(true), "windows_no_buffering");
    }

    #[test]
    fn cancellation_interrupts_readback_before_the_entire_file_is_read() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cancel.bin");
        std::fs::write(&path, vec![1; 256 * 1024]).unwrap();
        let read = Cell::new(0);
        let result = compute_readback_hashes_with_control(
            &path,
            &[HashAlgorithm::Xxh3],
            65536,
            |n| read.set(read.get() + n),
            || read.get() > 0,
        );
        assert!(
            matches!(result, Err(UncachedIoError::Io(e)) if e.kind() == io::ErrorKind::Interrupted)
        );
        assert!(read.get() > 0 && read.get() < 256 * 1024);
    }
}
