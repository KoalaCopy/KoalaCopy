use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::VolumeInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemOs {
    Windows,
    Macos,
    Linux,
}

struct CurrentSystem {
    os: SystemOs,
    paths: Vec<String>,
}

pub(crate) fn identify_system_volumes(volumes: &mut [VolumeInfo]) {
    identify_with_current_system(volumes, current_system().as_ref());
}

fn identify_with_current_system(volumes: &mut [VolumeInfo], current: Option<&CurrentSystem>) {
    // Find the current installation first, even if its system files cannot be read.
    if let Some(current) = current {
        mark_current_system(volumes, current);
    }

    for volume in volumes
        .iter_mut()
        .filter(|volume| volume.system_os.is_none() && volume.cloud_provider.is_none())
    {
        volume.system_os = installed_system(Path::new(&volume.mount_point));
    }
}

fn mark_current_system(volumes: &mut [VolumeInfo], current: &CurrentSystem) {
    for path in &current.paths {
        let index = volumes
            .iter()
            .enumerate()
            .filter(|(_, volume)| contains_path(&volume.mount_point, path, current.os))
            .max_by_key(|(_, volume)| volume.mount_point.len())
            .map(|(index, _)| index);
        if let Some(index) = index {
            volumes[index].system_os = Some(current.os);
        }
    }
}

fn normalized_path(path: &str, os: SystemOs) -> String {
    let normalized = if os == SystemOs::Windows {
        path.strip_prefix(r"\\?\")
            .unwrap_or(path)
            .replace('\\', "/")
            .to_lowercase()
    } else {
        path.to_owned()
    };
    if normalized == "/" {
        normalized
    } else {
        normalized.trim_end_matches('/').to_owned()
    }
}

fn contains_path(mount_point: &str, path: &str, os: SystemOs) -> bool {
    let mount = normalized_path(mount_point, os);
    let path = normalized_path(path, os);
    if mount.is_empty() {
        return false;
    }
    mount == path
        || (mount == "/" && path.starts_with('/'))
        || path
            .strip_prefix(&mount)
            .is_some_and(|remainder| remainder.starts_with('/'))
}

/// A small, read-only set of checks for conventional mounted installations.
/// This identifies installed system contents, not whether a volume is bootable.
/// Missing/inaccessible files, unmounted images and locked encrypted volumes are
/// intentionally left unclassified. Filesystem type and volume name are ignored.
fn installed_system(root: &Path) -> Option<SystemOs> {
    let root = root.canonicalize().ok()?;
    // Do not accept markers whose symlinks resolve to another volume or directory
    // outside this mount, e.g. an offline Linux os-release pointing into the host.
    let file = |relative: &str| {
        root.join(relative)
            .canonicalize()
            .is_ok_and(|path| path.starts_with(&root) && path.is_file())
    };
    let directory = |relative: &str| {
        root.join(relative)
            .canonicalize()
            .is_ok_and(|path| path.starts_with(&root) && path.is_dir())
    };

    if file("Windows/System32/ntoskrnl.exe") && file("Windows/System32/kernel32.dll") {
        return Some(SystemOs::Windows);
    }
    if file("System/Library/CoreServices/SystemVersion.plist")
        && file("System/Library/CoreServices/Finder.app/Contents/MacOS/Finder")
    {
        return Some(SystemOs::Macos);
    }
    if (file("etc/os-release") || file("usr/lib/os-release"))
        && file("usr/bin/env")
        && directory("proc")
        && directory("sys")
    {
        return Some(SystemOs::Linux);
    }
    None
}

#[cfg(windows)]
fn current_system() -> Option<CurrentSystem> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }

    let mut buffer = vec![0_u16; 260];
    // The API returns the required size when the initial buffer is too small.
    // https://learn.microsoft.com/windows/win32/api/sysinfoapi/nf-sysinfoapi-getsystemwindowsdirectoryw
    for _ in 0..2 {
        // SAFETY: The buffer is writable for exactly the supplied number of UTF-16 units.
        let length =
            unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 {
            return None;
        }
        if (length as usize) < buffer.len() {
            return Some(CurrentSystem {
                os: SystemOs::Windows,
                paths: vec![OsString::from_wide(&buffer[..length as usize])
                    .to_string_lossy()
                    .into_owned()],
            });
        }
        buffer.resize(length as usize + 1, 0);
    }
    None
}

#[cfg(target_os = "macos")]
fn current_system() -> Option<CurrentSystem> {
    // Modern macOS splits the startup installation into System and Data volumes.
    // Only the active Data mount is included; other APFS volumes are not inferred.
    Some(CurrentSystem {
        os: SystemOs::Macos,
        paths: vec!["/".into(), "/System/Volumes/Data".into()],
    })
}

#[cfg(target_os = "linux")]
fn current_system() -> Option<CurrentSystem> {
    Some(CurrentSystem {
        os: SystemOs::Linux,
        paths: vec!["/".into()],
    })
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn current_system() -> Option<CurrentSystem> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(mount_point: &str) -> VolumeInfo {
        VolumeInfo {
            name: "Data".into(),
            mount_point: mount_point.into(),
            file_system: "NTFS".into(),
            total_bytes: 0,
            available_bytes: 0,
            is_removable: false,
            is_read_only: false,
            system_os: None,
            cloud_provider: None,
        }
    }

    fn touch(root: &Path, relative: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"test fixture").unwrap();
    }

    #[test]
    fn windows_mount_matching_handles_case_slashes_and_non_c_installations() {
        assert!(contains_path("d:\\", r"D:\Windows", SystemOs::Windows));
        assert!(contains_path("D:/", r"\\?\D:\Windows", SystemOs::Windows));
        assert!(!contains_path("C:\\", r"D:\Windows", SystemOs::Windows));
        assert!(!contains_path(r"D:\Win", r"D:\Windows", SystemOs::Windows));
    }

    #[test]
    fn paths_require_component_boundaries() {
        assert!(contains_path("/", "/etc", SystemOs::Linux));
        assert!(contains_path("/mnt/os/", "/mnt/os/etc", SystemOs::Linux));
        assert!(!contains_path(
            "/mnt/os",
            "/mnt/os-backup/etc",
            SystemOs::Linux
        ));
        assert!(!contains_path("/mnt/OS", "/mnt/os/etc", SystemOs::Linux));
        assert!(!contains_path("", "/etc", SystemOs::Linux));
    }

    #[test]
    fn current_installation_uses_only_longest_matching_mount() {
        let mut volumes = [volume("Q:/"), volume("Q:/OS"), volume("Q:/Other")];
        let current = CurrentSystem {
            os: SystemOs::Windows,
            paths: vec!["q:/OS/Windows".into()],
        };
        mark_current_system(&mut volumes, &current);
        assert_eq!(
            volumes.iter().map(|v| v.system_os).collect::<Vec<_>>(),
            [None, Some(SystemOs::Windows), None]
        );
    }

    #[test]
    fn macos_marks_active_system_and_data_but_not_other_volumes() {
        let mut volumes = [
            volume("/"),
            volume("/System/Volumes/Data"),
            volume("/System/Volumes/Preboot"),
            volume("/Volumes/Media"),
        ];
        let current = CurrentSystem {
            os: SystemOs::Macos,
            paths: vec!["/".into(), "/System/Volumes/Data".into()],
        };
        mark_current_system(&mut volumes, &current);
        assert_eq!(
            volumes.iter().map(|v| v.system_os).collect::<Vec<_>>(),
            [Some(SystemOs::Macos), Some(SystemOs::Macos), None, None]
        );
    }

    #[test]
    fn ordinary_data_disks_and_partial_markers_are_not_system_disks() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(installed_system(root.path()), None);
        touch(root.path(), "Windows/System32/ntoskrnl.exe");
        touch(
            root.path(),
            "System/Library/CoreServices/SystemVersion.plist",
        );
        touch(root.path(), "etc/os-release");
        assert_eq!(installed_system(root.path()), None);
    }

    #[test]
    fn cloud_mount_is_not_probed_as_an_offline_system_installation() {
        let root = tempfile::tempdir().unwrap();
        touch(root.path(), "Windows/System32/ntoskrnl.exe");
        touch(root.path(), "Windows/System32/kernel32.dll");
        let mut mounted = volume(root.path().to_str().unwrap());
        mounted.cloud_provider = Some(crate::CloudProvider::GoogleDrive);
        let mut volumes = [mounted];
        identify_with_current_system(&mut volumes, None);
        assert_eq!(volumes[0].system_os, None);
    }

    #[test]
    fn recognizes_windows_installation_markers() {
        let root = tempfile::tempdir().unwrap();
        touch(root.path(), "Windows/System32/ntoskrnl.exe");
        touch(root.path(), "Windows/System32/kernel32.dll");
        assert_eq!(installed_system(root.path()), Some(SystemOs::Windows));
    }

    #[test]
    fn recognizes_macos_installation_markers() {
        let root = tempfile::tempdir().unwrap();
        touch(
            root.path(),
            "System/Library/CoreServices/SystemVersion.plist",
        );
        touch(
            root.path(),
            "System/Library/CoreServices/Finder.app/Contents/MacOS/Finder",
        );
        assert_eq!(installed_system(root.path()), Some(SystemOs::Macos));
    }

    #[test]
    fn recognizes_linux_installation_with_both_os_release_locations() {
        for marker in ["etc/os-release", "usr/lib/os-release"] {
            let root = tempfile::tempdir().unwrap();
            touch(root.path(), marker);
            touch(root.path(), "usr/bin/env");
            std::fs::create_dir(root.path().join("proc")).unwrap();
            std::fs::create_dir(root.path().join("sys")).unwrap();
            assert_eq!(installed_system(root.path()), Some(SystemOs::Linux));
        }
    }

    #[test]
    fn volume_label_and_filesystem_do_not_imply_an_operating_system() {
        let root = tempfile::tempdir().unwrap();
        for (name, filesystem) in [
            ("Windows", "NTFS"),
            ("Macintosh HD", "APFS"),
            ("Linux", "ext4"),
        ] {
            let mut volumes = [volume(root.path().to_str().unwrap())];
            volumes[0].name = name.into();
            volumes[0].file_system = filesystem.into();
            identify_with_current_system(&mut volumes, None);
            assert_eq!(volumes[0].system_os, None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn native_windows_directory_resolves_to_a_mounted_system_volume() {
        let current = current_system().expect("Windows should expose its system directory");
        assert_eq!(current.os, SystemOs::Windows);
        assert!(Path::new(&current.paths[0]).is_dir());
        assert!(crate::list_mounted_volumes().iter().any(|volume| {
            volume.system_os == Some(SystemOs::Windows)
                && contains_path(&volume.mount_point, &current.paths[0], SystemOs::Windows)
        }));
    }

    #[cfg(unix)]
    #[test]
    fn external_symlink_markers_are_not_attributed_to_the_mount() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        touch(external.path(), "ntoskrnl.exe");
        touch(root.path(), "Windows/System32/kernel32.dll");
        std::os::unix::fs::symlink(
            external.path().join("ntoskrnl.exe"),
            root.path().join("Windows/System32/ntoskrnl.exe"),
        )
        .unwrap();
        assert_eq!(installed_system(root.path()), None);
    }
}
