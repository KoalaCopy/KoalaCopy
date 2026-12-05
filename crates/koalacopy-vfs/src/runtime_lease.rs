use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// One runtime owns recovery transitions for a database. The lock is released by
/// the OS on exit/crash; the lock file itself is deliberately never unlinked.
pub struct RuntimeLease {
    _file: File,
}

pub fn acquire_runtime_lease(database: &Path) -> io::Result<RuntimeLease> {
    let lock_path = database.with_extension("runtime.lock");
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = options.open(lock_path)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is owned and remains open for the lease lifetime.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(any(windows, unix)))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "exclusive runtime ownership unavailable",
    ));
    #[cfg(any(windows, unix))]
    Ok(RuntimeLease { _file: file })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_owner_can_recover_tasks_until_its_lease_is_released() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state.db");
        let owner = acquire_runtime_lease(&path).unwrap();
        assert!(acquire_runtime_lease(&path).is_err());
        drop(owner);
        assert!(acquire_runtime_lease(&path).is_ok());
    }
}
