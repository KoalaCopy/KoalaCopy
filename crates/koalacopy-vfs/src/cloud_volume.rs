//! Identifies mounted cloud disks using OS mount metadata, never account settings
//! or directory contents. Generic rclone/WebDAV remotes cannot reveal their
//! provider when the user has assigned an arbitrary name, so remain unclassified.

use serde::{Deserialize, Serialize};

use crate::VolumeInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudProvider {
    GoogleDrive,
    Onedrive,
    Dropbox,
    Icloud,
    BaiduNetdisk,
    AliyunDrive,
    Quark,
    #[serde(rename = "cloud_115")]
    Cloud115,
    Pcloud,
}

impl CloudProvider {
    fn label(self) -> &'static str {
        match self {
            Self::GoogleDrive => "Google Drive",
            Self::Onedrive => "OneDrive",
            Self::Dropbox => "Dropbox",
            Self::Icloud => "iCloud Drive",
            Self::BaiduNetdisk => "百度网盘",
            Self::AliyunDrive => "阿里云盘",
            Self::Quark => "夸克网盘",
            Self::Cloud115 => "115 网盘",
            Self::Pcloud => "pCloud",
        }
    }
}

#[derive(Default)]
struct MountEvidence {
    mount_point: String,
    source: String,
    fs_type: String,
    device: String,
    remote: bool,
    read_only: bool,
}

pub(crate) fn identify_cloud_volumes(volumes: &mut Vec<VolumeInfo>) {
    merge_mounts(volumes, platform_mounts(volumes));
}

fn merge_mounts(volumes: &mut Vec<VolumeInfo>, mounts: Vec<MountEvidence>) {
    for evidence in mounts {
        if let Some(volume) = volumes
            .iter_mut()
            .find(|volume| same_mount(&volume.mount_point, &evidence.mount_point))
        {
            volume.cloud_provider = classify(&volume.name, &evidence);
        } else {
            if let Some(provider) = classify("", &evidence) {
                // sysinfo may omit remote/FUSE drives. Do not query a cloud quota
                // or touch remote files just to display its icon. Zero is unknown.
                volumes.push(VolumeInfo {
                    name: provider.label().into(),
                    mount_point: evidence.mount_point,
                    file_system: evidence.fs_type,
                    total_bytes: 0,
                    available_bytes: 0,
                    is_removable: false,
                    is_read_only: evidence.read_only,
                    system_os: None,
                    cloud_provider: Some(provider),
                });
            }
        }
    }
}

fn same_mount(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a.replace('/', "\\")
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(b.replace('/', "\\").trim_end_matches('\\'))
    }
    #[cfg(not(windows))]
    {
        a.trim_end_matches('/') == b.trim_end_matches('/')
    }
}

fn label_provider(label: &str) -> Option<CloudProvider> {
    // Exact names only: "Backup of Google Drive" is an ordinary folder/label.
    match label.trim().to_lowercase().as_str() {
        "google drive" | "googledrive" | "google 云端硬盘" | "google 雲端硬碟" => {
            Some(CloudProvider::GoogleDrive)
        }
        "onedrive" | "one drive" => Some(CloudProvider::Onedrive),
        "dropbox" => Some(CloudProvider::Dropbox),
        "icloud" | "icloud drive" | "icloud 云盘" | "icloud 雲碟" => {
            Some(CloudProvider::Icloud)
        }
        "百度网盘" | "百度網盤" | "baidu netdisk" | "baidunetdisk" | "baidupan" => {
            Some(CloudProvider::BaiduNetdisk)
        }
        "阿里云盘" | "阿里雲盤" | "alipan" | "aliyundrive" | "aliyun drive" => {
            Some(CloudProvider::AliyunDrive)
        }
        "夸克网盘" | "夸克網盤" | "quark" | "quark drive" => Some(CloudProvider::Quark),
        "115" | "115网盘" | "115 网盘" | "115云盘" | "115 drive" => {
            Some(CloudProvider::Cloud115)
        }
        "pcloud" | "pcloud drive" => Some(CloudProvider::Pcloud),
        _ => None,
    }
}

fn endpoint_provider(source: &str) -> Option<CloudProvider> {
    let source = source.replace('\\', "/").to_ascii_lowercase();
    let host = if let Some((scheme, rest)) = source.split_once("://") {
        if !matches!(scheme, "http" | "https" | "webdav" | "webdavs") {
            return None;
        }
        // URL userinfo is not retained or logged.
        rest.split('/')
            .next()?
            .rsplit('@')
            .next()?
            .split(':')
            .next()?
    } else if let Some(rest) = source.strip_prefix("//") {
        // Windows WebDAV UNC hosts may contain @SSL and/or @443.
        rest.split('/').next()?.split('@').next()?
    } else {
        return None;
    };
    match host.trim_end_matches('.') {
        "d.docs.live.net" => Some(CloudProvider::Onedrive),
        "webdav.pcloud.com" | "ewebdav.pcloud.com" => Some(CloudProvider::Pcloud),
        // OneDrive for Business uses a tenant-specific *-my.sharepoint.com host.
        host if host
            .strip_suffix("-my.sharepoint.com")
            .is_some_and(|tenant| {
                !tenant.is_empty()
                    && tenant
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-')
            }) =>
        {
            Some(CloudProvider::Onedrive)
        }
        _ => None,
    }
}

fn classify(label: &str, mount: &MountEvidence) -> Option<CloudProvider> {
    if let Some(provider) = endpoint_provider(&mount.source) {
        return Some(provider);
    }
    let fs = mount.fs_type.to_ascii_lowercase();
    let device = mount.device.to_ascii_lowercase();
    // Providers with a service-specific filesystem identify themselves even
    // after a user renames the displayed volume. These are not generic FUSE names.
    match fs.as_str() {
        "drivefs"
        | "googledrivefs"
        | "dfsfuse_dfs"
        | "fuse.google-drive-ocamlfuse"
        | "fuse.gdfuse" => return Some(CloudProvider::GoogleDrive),
        "pcloud" | "pcloudfs" | "fuse.pcloud" | "fuse.pcloudfs" => {
            return Some(CloudProvider::Pcloud)
        }
        _ => {}
    }
    // Drive letters backed by a virtual volume namespace differ from ordinary
    // HarddiskVolume physical disks (including local sync folders). Require an
    // explicit brand label as a second signal. A generic WinFsp/rclone name is
    // user-controlled and alone is intentionally insufficient.
    if !mount.remote
        && device.starts_with(r"\device\volume{")
        && device.ends_with('}')
        && !["rclone", "fuse", "winfsp", "dokan"]
            .iter()
            .any(|generic| fs.contains(generic))
    {
        return label_provider(label);
    }
    None
}

#[cfg(windows)]
fn platform_mounts(volumes: &[VolumeInfo]) -> Vec<MountEvidence> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn QueryDosDeviceW(name: *const u16, target: *mut u16, capacity: u32) -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetLogicalDrives() -> u32;
    }
    #[link(name = "mpr")]
    extern "system" {
        fn WNetGetConnectionW(local: *const u16, remote: *mut u16, length: *mut u32) -> u32;
    }
    fn decode(buffer: &[u16]) -> String {
        let length = buffer
            .iter()
            .position(|ch| *ch == 0)
            .unwrap_or(buffer.len());
        OsString::from_wide(&buffer[..length])
            .to_string_lossy()
            .into_owned()
    }
    // These APIs inspect currently assigned local drive mappings, not files or
    // provider configuration. QueryDosDevice's first string is its current map.
    // https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-querydosdevicew
    // https://learn.microsoft.com/windows/win32/api/winnetwk/nf-winnetwk-wnetgetconnectionw
    let mut mounts = Vec::new();
    // SAFETY: GetLogicalDrives takes no arguments and returns a value bitmask.
    let drives = unsafe { GetLogicalDrives() };
    for index in 0..26 {
        if drives & (1 << index) == 0 {
            continue;
        }
        let letter = char::from(b'A' + index as u8);
        let mount_point = format!("{letter}:\\");
        let root: Vec<u16> = mount_point.encode_utf16().chain([0]).collect();
        let local: Vec<u16> = format!("{letter}:").encode_utf16().chain([0]).collect();
        // SAFETY: root and local are live, NUL-terminated UTF-16 strings.
        let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
        if !matches!(drive_type, 2 | 3 | 4) {
            continue;
        }
        let remote = drive_type == 4;
        let mut buffer = vec![0_u16; 32768];
        // SAFETY: buffer has the supplied writable capacity.
        let device =
            if unsafe { QueryDosDeviceW(local.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) }
                > 0
            {
                decode(&buffer)
            } else {
                String::new()
            };
        let source = if remote {
            buffer.fill(0);
            let mut length = buffer.len() as u32;
            // SAFETY: local is NUL-terminated; buffer and length are writable.
            if unsafe { WNetGetConnectionW(local.as_ptr(), buffer.as_mut_ptr(), &mut length) } == 0
            {
                decode(&buffer)
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let fs_type = volumes
            .iter()
            .find(|volume| same_mount(&volume.mount_point, &mount_point))
            .map(|volume| volume.file_system.clone())
            .unwrap_or_else(|| "Network".into());
        mounts.push(MountEvidence {
            mount_point,
            source,
            fs_type,
            device,
            remote,
            read_only: false,
        });
    }
    mounts
}

#[cfg(target_os = "linux")]
fn platform_mounts(_volumes: &[VolumeInfo]) -> Vec<MountEvidence> {
    use std::io::Read;
    let Ok(file) = std::fs::File::open("/proc/self/mountinfo") else {
        return Vec::new();
    };
    let mut content = String::new();
    if file
        .take(4 * 1024 * 1024)
        .read_to_string(&mut content)
        .is_err()
    {
        return Vec::new();
    }
    parse_linux_mounts(&content)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_mounts(content: &str) -> Vec<MountEvidence> {
    let unescape = |field: &str| {
        field
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\")
    };
    content
        .lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mut header = before.split_whitespace();
            let mount_point = unescape(header.nth(4)?);
            let read_only = header.next()?.split(',').any(|flag| flag == "ro");
            let mut fields = after.split_whitespace();
            let fs_type = fields.next()?.to_owned();
            let source = unescape(fields.next()?);
            let remote = matches!(fs_type.as_str(), "davfs" | "davfs2" | "fuse.davfs" | "cifs");
            Some(MountEvidence {
                mount_point,
                fs_type,
                source,
                remote,
                read_only,
                ..Default::default()
            })
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn platform_mounts(_volumes: &[VolumeInfo]) -> Vec<MountEvidence> {
    use std::ffi::CStr;
    // MNT_NOWAIT reads the kernel mount table without waiting for remote servers.
    // Use owned storage: getmntinfo's shared static array is not thread-safe.
    // SAFETY: a null/zero buffer asks getfsstat for only the current entry count.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }
    let capacity = count as usize + 8;
    let Some(bytes) = capacity.checked_mul(std::mem::size_of::<libc::statfs>()) else {
        return Vec::new();
    };
    let Ok(bytes) = libc::c_int::try_from(bytes) else {
        return Vec::new();
    };
    let mut entries = Vec::<libc::statfs>::with_capacity(capacity);
    // SAFETY: entries owns the writable allocation for the supplied byte count.
    let count = unsafe { libc::getfsstat(entries.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }
    // SAFETY: getfsstat initializes the returned entries up to buffer capacity.
    unsafe {
        entries.set_len((count as usize).min(capacity));
    }
    entries
        .iter()
        .map(|entry| {
            // SAFETY: Darwin statfs mount-table string fields are NUL-terminated.
            let mount_point = unsafe { CStr::from_ptr(entry.f_mntonname.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            let source = unsafe { CStr::from_ptr(entry.f_mntfromname.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            let fs_type = unsafe { CStr::from_ptr(entry.f_fstypename.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            let remote = matches!(fs_type.as_str(), "webdav" | "smbfs");
            let read_only = entry.f_flags & libc::MNT_RDONLY as u32 != 0;
            MountEvidence {
                mount_point,
                source,
                fs_type,
                remote,
                read_only,
                ..Default::default()
            }
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_mounts(_volumes: &[VolumeInfo]) -> Vec<MountEvidence> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn virtual_mount() -> MountEvidence {
        MountEvidence {
            device: r"\Device\Volume{00000000-0000-0000-0000-000000000000}".into(),
            fs_type: "FAT32".into(),
            ..Default::default()
        }
    }

    #[test]
    fn cloud_provider_serialization_matches_frontend_contract() {
        let cases = [
            (CloudProvider::GoogleDrive, "google_drive"),
            (CloudProvider::Onedrive, "onedrive"),
            (CloudProvider::Dropbox, "dropbox"),
            (CloudProvider::Icloud, "icloud"),
            (CloudProvider::BaiduNetdisk, "baidu_netdisk"),
            (CloudProvider::AliyunDrive, "aliyun_drive"),
            (CloudProvider::Quark, "quark"),
            (CloudProvider::Cloud115, "cloud_115"),
            (CloudProvider::Pcloud, "pcloud"),
        ];
        for (provider, expected) in cases {
            assert_eq!(serde_json::to_value(provider).unwrap(), expected);
        }
    }

    #[test]
    fn identifies_explicit_brand_on_virtual_volume() {
        let cases = [
            ("Google Drive", CloudProvider::GoogleDrive),
            ("OneDrive", CloudProvider::Onedrive),
            ("Dropbox", CloudProvider::Dropbox),
            ("iCloud Drive", CloudProvider::Icloud),
            ("百度网盘", CloudProvider::BaiduNetdisk),
            ("Alipan", CloudProvider::AliyunDrive),
            ("夸克网盘", CloudProvider::Quark),
            ("115 网盘", CloudProvider::Cloud115),
            ("pCloud Drive", CloudProvider::Pcloud),
        ];
        for (label, provider) in cases {
            assert_eq!(classify(label, &virtual_mount()), Some(provider));
        }
    }

    #[test]
    fn local_disks_sync_folder_names_and_backups_do_not_imply_cloud() {
        let local = MountEvidence {
            device: r"\Device\HarddiskVolume3".into(),
            fs_type: "NTFS".into(),
            ..Default::default()
        };
        assert_eq!(classify("Google Drive", &local), None);
        assert_eq!(classify("OneDrive", &local), None);
        assert_eq!(classify("Google Drive Backup", &virtual_mount()), None);
        assert_eq!(classify("CloudDrive", &virtual_mount()), None);
    }

    #[test]
    fn generic_rclone_remote_or_label_does_not_reveal_provider() {
        let rclone = MountEvidence {
            fs_type: "fuse.rclone".into(),
            source: "onedrive:".into(),
            ..virtual_mount()
        };
        assert_eq!(classify("OneDrive", &rclone), None);
        let winfsp = MountEvidence {
            device: r"\Device\WinFsp.Disk{abcd}".into(),
            fs_type: "FUSE".into(),
            ..Default::default()
        };
        assert_eq!(classify("Google Drive", &winfsp), None);
        let generic = MountEvidence {
            fs_type: "FUSE".into(),
            ..virtual_mount()
        };
        assert_eq!(classify("OneDrive", &generic), None);
    }

    #[test]
    fn recognizes_official_webdav_hosts_without_suffix_spoofing() {
        assert_eq!(
            endpoint_provider(r"\\D.DOCS.LIVE.NET@SSL@443\DavWWWRoot\account"),
            Some(CloudProvider::Onedrive)
        );
        assert_eq!(
            endpoint_provider("https://tenant-my.sharepoint.com/personal/user"),
            Some(CloudProvider::Onedrive)
        );
        assert_eq!(
            endpoint_provider("https://webdav.pcloud.com:443/"),
            Some(CloudProvider::Pcloud)
        );
        assert_eq!(
            endpoint_provider(r"\\ewebdav.pcloud.com@SSL\DavWWWRoot"),
            Some(CloudProvider::Pcloud)
        );
        for source in [
            "https://webdav.pcloud.com.evil.example/",
            "https://fake-my.sharepoint.com.evil/",
            "https://not.sharepoint.com/",
            r"\\nas\OneDrive",
            "https://example.com/webdav.pcloud.com",
        ] {
            assert_eq!(endpoint_provider(source), None, "{source}");
        }
    }

    #[test]
    fn dedicated_filesystem_survives_renamed_volume() {
        let mount = MountEvidence {
            fs_type: "fuse.google-drive-ocamlfuse".into(),
            ..Default::default()
        };
        assert_eq!(
            classify("Production files", &mount),
            Some(CloudProvider::GoogleDrive)
        );
        let mount = MountEvidence {
            fs_type: "fuse.pcloud".into(),
            ..Default::default()
        };
        assert_eq!(classify("Studio", &mount), Some(CloudProvider::Pcloud));
    }

    #[test]
    fn parses_linux_mount_table_with_escaped_spaces() {
        let mounts = parse_linux_mounts("44 24 0:42 / /media/Cloud\\040Disk rw,nosuid - fuse.google-drive-ocamlfuse gdrive rw\n45 24 0:43 / /media/pcloud rw - davfs https://webdav.pcloud.com/ rw\nmalformed");
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].mount_point, "/media/Cloud Disk");
        assert_eq!(classify("", &mounts[0]), Some(CloudProvider::GoogleDrive));
        assert_eq!(classify("", &mounts[1]), Some(CloudProvider::Pcloud));
    }

    #[test]
    fn preserves_read_only_remote_mount_metadata() {
        let mounts = parse_linux_mounts(
            "45 24 0:43 / /media/pcloud ro,nosuid - davfs https://webdav.pcloud.com/ rw",
        );
        assert!(mounts[0].read_only);
        assert_eq!(classify("", &mounts[0]), Some(CloudProvider::Pcloud));
    }

    #[test]
    fn includes_dedicated_cloud_mounts_omitted_by_sysinfo_without_duplicates() {
        let mut volumes = Vec::new();
        let evidence = || MountEvidence {
            mount_point: "/Volumes/Cloud".into(),
            fs_type: "fuse.pcloud".into(),
            read_only: true,
            ..Default::default()
        };
        merge_mounts(&mut volumes, vec![evidence()]);
        merge_mounts(&mut volumes, vec![evidence()]);
        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0].cloud_provider, Some(CloudProvider::Pcloud));
        assert!(volumes[0].is_read_only);
        assert_eq!(volumes[0].total_bytes, 0);
        assert_eq!(volumes[0].system_os, None);
    }
}
