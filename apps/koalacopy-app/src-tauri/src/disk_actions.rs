//! Native storage menu actions. No operation force-unmounts a volume.
use std::path::{Component, Path};

use koalacopy_mhl::{
    load_latest_generation_records, parse_chain_file, verify_directory_against_mhl,
    MhlVerifyReport, ASCMHL_CHAIN_FILE, ASCMHL_DIR_NAME,
};
use koalacopy_vfs::{is_system_junk_entry, list_mounted_volumes, VolumeInfo};
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::AppRuntimeState;

#[derive(Debug, Serialize)]
pub struct DiskFolder {
    name: String,
    path: String,
}

#[derive(Debug, Serialize)]
pub struct DiskVerificationError {
    path: String,
    message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct DiskVerification {
    reports: Vec<MhlVerifyReport>,
    errors: Vec<DiskVerificationError>,
}

#[tauri::command]
pub async fn verify_disk_mhl(app: AppHandle, path: String) -> Result<DiskVerification, String> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppRuntimeState>();
        let jobs = state.active_jobs.lock().map_err(|_| "无法读取传输状态。")?;
        let _session = state.session_store()?;
        require_idle(jobs.is_empty())?;
        // The same lock guards transfer registration, rename and eject. Keep the
        // device protected throughout this independent verification read.
        verify_tree(Path::new(&path))
    })
    .await
    .map_err(|error| error.to_string())?
}

fn verify_tree(root: &Path) -> Result<DiskVerification, String> {
    if !root.is_absolute() || !root.is_dir() {
        return Err("请选择有效的绝对文件夹路径。".into());
    }
    let mut result = DiskVerification::default();
    let mut pending = vec![root.to_path_buf()];
    let mut manifests = 0;
    while let Some(folder) = pending.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) => {
                result.errors.push(DiskVerificationError {
                    path: folder.to_string_lossy().into_owned(),
                    message: error.to_string(),
                });
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    result.errors.push(DiskVerificationError {
                        path: folder.to_string_lossy().into_owned(),
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_system_junk_entry(&name) {
                continue;
            }
            let metadata = match std::fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(error) => {
                    result.errors.push(DiskVerificationError {
                        path: entry.path().to_string_lossy().into_owned(),
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            if is_link(&metadata) {
                result.errors.push(DiskVerificationError {
                    path: entry.path().to_string_lossy().into_owned(),
                    message: "链接、重解析点或云占位条目不能静默跳过后宣称磁盘验证通过。".into(),
                });
                continue;
            }
            if !metadata.is_dir() {
                continue;
            }
            if name.eq_ignore_ascii_case(ASCMHL_DIR_NAME) {
                let chain = entry.path().join(ASCMHL_CHAIN_FILE);
                match std::fs::symlink_metadata(&chain) {
                    Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {
                        manifests += 1;
                        match verify_manifest_root(&folder) {
                            Ok(report) => result.reports.push(report),
                            Err(error) => result.errors.push(DiskVerificationError {
                                path: folder.to_string_lossy().into_owned(),
                                message: error.to_string(),
                            }),
                        }
                    }
                    Ok(_) => result.errors.push(DiskVerificationError {
                        path: chain.to_string_lossy().into_owned(),
                        message: "ASC MHL 清单不是普通文件。".into(),
                    }),
                    Err(error) => result.errors.push(DiskVerificationError {
                        path: chain.to_string_lossy().into_owned(),
                        message: error.to_string(),
                    }),
                }
            } else {
                pending.push(entry.path());
            }
        }
    }
    if manifests == 0 {
        result.errors.push(DiskVerificationError {
            path: root.to_string_lossy().into_owned(),
            message: "未找到 ASC MHL 校验清单，无法验证文件完整性。".into(),
        });
    }
    result.reports.sort_by(|a, b| a.root_path.cmp(&b.root_path));
    result.errors.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(result)
}

fn checked_manifest_path(root: &Path, relative: &str) -> Result<(), String> {
    let relative = relative.replace('\\', "/");
    let path = Path::new(&relative);
    if relative.is_empty()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(format!("ASC MHL 含无效的相对路径：{relative}"));
    }
    let mut target = root.to_path_buf();
    for part in path.components() {
        target.push(part);
        match std::fs::symlink_metadata(&target) {
            Ok(metadata) if is_link(&metadata) => {
                return Err(format!(
                    "ASC MHL 文件路径包含链接或重解析点：{}",
                    target.display()
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(format!("{}：{error}", target.display())),
        }
    }
    Ok(())
}

fn verify_manifest_root(root: &Path) -> Result<MhlVerifyReport, String> {
    let metadata_root = root.join(ASCMHL_DIR_NAME);
    let chain = parse_chain_file(&metadata_root.join(ASCMHL_CHAIN_FILE))
        .map_err(|error| error.to_string())?;
    let latest = chain
        .iter()
        .max_by_key(|entry| entry.sequence_nr)
        .ok_or("ASC MHL 清单链为空。")?;
    checked_manifest_path(&metadata_root, &latest.file_name)?;
    let (_, _, records) = load_latest_generation_records(root)
        .map_err(|error| error.to_string())?
        .ok_or("ASC MHL 清单不可用。")?;
    if records.is_empty() {
        return Err("ASC MHL 清单没有可校验的文件记录。".into());
    }
    for (relative, record) in &records {
        checked_manifest_path(root, relative)?;
        if record.hashes.is_empty() {
            return Err(format!("ASC MHL 文件记录没有受支持的校验值：{relative}"));
        }
    }
    verify_directory_against_mhl(root).map_err(|error| error.to_string())
}

fn is_link(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

#[tauri::command]
pub async fn list_disk_folders(path: String) -> Result<Vec<DiskFolder>, String> {
    tokio::task::spawn_blocking(move || read_folders(Path::new(&path)))
        .await
        .map_err(|error| error.to_string())?
}

fn read_folders(root: &Path) -> Result<Vec<DiskFolder>, String> {
    if !root.is_absolute() || !root.is_dir() {
        return Err("请选择有效的绝对文件夹路径。".into());
    }
    let mut folders = Vec::new();
    for entry in std::fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_system_junk_entry(&name) || name.eq_ignore_ascii_case("ascmhl") {
            continue;
        }
        let metadata = entry.metadata().map_err(|error| error.to_string())?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
            || metadata.file_type().is_symlink()
        {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            // Junctions, cloud placeholders and directory symlinks may point elsewhere.
            if metadata.file_attributes() & 0x400 != 0 {
                continue;
            }
        }
        folders.push(DiskFolder {
            name,
            path: entry.path().to_string_lossy().into_owned(),
        });
    }
    folders.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.name.cmp(&b.name))
    });
    Ok(folders)
}

#[tauri::command]
pub async fn rename_disk(app: AppHandle, path: String, label: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppRuntimeState>();
        // Hold the lock until the native action completes. Starting another transfer
        // cannot race the idle check and begin using the disk during this operation.
        let jobs = state.active_jobs.lock().map_err(|_| "无法读取传输状态。")?;
        let _session = state.session_store()?;
        require_idle(jobs.is_empty())?;
        let volumes = list_mounted_volumes();
        let volume = writable_menu_volume(&volumes, &path, false)?;
        validate_label(&label, &volume.file_system)?;
        platform::rename(&volume.mount_point, &label)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn eject_disk(app: AppHandle, path: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppRuntimeState>();
        let jobs = state.active_jobs.lock().map_err(|_| "无法读取传输状态。")?;
        let _session = state.session_store()?;
        require_idle(jobs.is_empty())?;
        let volumes = list_mounted_volumes();
        let volume = writable_menu_volume(&volumes, &path, true)?;
        platform::eject(&volume.mount_point)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn require_idle(idle: bool) -> Result<(), String> {
    if idle {
        Ok(())
    } else {
        Err("传输进行中，暂时无法重命名或弹出磁盘。".into())
    }
}

fn normalized_root(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn writable_menu_volume<'a>(
    volumes: &'a [VolumeInfo],
    path: &str,
    eject: bool,
) -> Result<&'a VolumeInfo, String> {
    let volume = volumes
        .iter()
        .find(|volume| normalized_root(&volume.mount_point) == normalized_root(path))
        .ok_or("只能操作已挂载的磁盘根目录。")?;
    if volume.system_os.is_some() || volume.cloud_provider.is_some() {
        return Err("系统磁盘和云盘不支持此操作。".into());
    }
    if eject && !volume.is_removable {
        return Err("只支持安全弹出可移动磁盘。".into());
    }
    if !eject && volume.is_read_only {
        return Err("只读磁盘不能重命名。".into());
    }
    Ok(volume)
}

fn validate_label(label: &str, filesystem: &str) -> Result<(), String> {
    let max = if filesystem.eq_ignore_ascii_case("exfat")
        || filesystem.to_ascii_lowercase().starts_with("fat")
    {
        11
    } else {
        32
    };
    if label.is_empty() || label.trim() != label || label.encode_utf16().count() > max {
        return Err(format!(
            "磁盘名称须为 1–{max} 个字符，且不能以空格开头或结尾。"
        ));
    }
    if label
        .chars()
        .any(|c| c.is_control() || "\\/:*?\"<>|+.,;=[]".contains(c))
    {
        return Err("磁盘名称含有不支持的字符。".into());
    }
    Ok(())
}

#[cfg(windows)]
mod platform {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetVolumeLabelW(root: *const u16, label: *const u16) -> i32;
    }
    #[link(name = "cfgmgr32")]
    extern "system" {
        fn CM_Locate_DevNodeW(device: *mut u32, id: *mut u16, flags: u32) -> u32;
        fn CM_Request_Device_EjectW(
            device: u32,
            veto_type: *mut u32,
            veto_name: *mut u16,
            name_length: u32,
            flags: u32,
        ) -> u32;
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }

    pub fn rename(path: &str, label: &str) -> Result<(), String> {
        let root = wide(&format!("{}\\", path.trim_end_matches(['\\', '/'])));
        let label = wide(label);
        if unsafe { SetVolumeLabelW(root.as_ptr(), label.as_ptr()) } == 0 {
            return Err(format!(
                "Windows 无法重命名磁盘：{}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    pub fn eject(path: &str) -> Result<(), String> {
        let drive = path.trim_end_matches(['\\', '/']);
        let bytes = drive.as_bytes();
        if bytes.len() != 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
            return Err("目前只支持弹出带盘符的可移动磁盘。".into());
        }
        // CIM only resolves the selected drive to its PnP device. The script is
        // constant; the strictly validated drive letter is passed as data.
        const LOOKUP: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$logical = Get-CimInstance Win32_LogicalDisk -Filter ("DeviceID='" + $env:KOALACOPY_EJECT_DRIVE + "'")
if (-not $logical) { throw 'The selected drive is no longer mounted.' }
$partitions = @(Get-CimAssociatedInstance -InputObject $logical -Association Win32_LogicalDiskToPartition)
$disks = @($partitions | ForEach-Object { Get-CimAssociatedInstance -InputObject $_ -Association Win32_DiskDriveToDiskPartition } | Sort-Object DeviceID -Unique)
if ($disks.Count -ne 1) { throw 'The drive cannot be mapped to one physical device.' }
$allPartitions = @(Get-CimAssociatedInstance -InputObject $disks[0] -Association Win32_DiskDriveToDiskPartition)
if (@($allPartitions | Where-Object { $_.BootPartition }).Count -gt 0) { throw 'Refusing to eject a disk containing a boot partition.' }
if (-not $disks[0].PNPDeviceID) { throw 'No PnP device identifier is available.' }
$disks[0].PNPDeviceID | ConvertTo-Json -Compress
"#;
        let output = Command::new("powershell.exe")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                LOOKUP,
            ])
            .env("KOALACOPY_EJECT_DRIVE", drive)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
            .map_err(|error| format!("无法查询磁盘设备：{error}"))?;
        if !output.status.success() {
            return Err(format!(
                "无法安全弹出：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let device_id: String = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("无法识别磁盘设备：{error}"))?;
        let mut id = wide(&device_id);
        let mut device = 0;
        let locate = unsafe { CM_Locate_DevNodeW(&mut device, id.as_mut_ptr(), 0) };
        if locate != 0 {
            return Err(format!("磁盘设备已不可用（Windows 错误 {locate}）。"));
        }
        let mut veto = 0;
        let mut name = [0u16; 260];
        // PnP performs the safe-removal checks and may veto if another app has
        // open handles. Never fall back to a forced dismount or device disable.
        let result = unsafe {
            CM_Request_Device_EjectW(device, &mut veto, name.as_mut_ptr(), name.len() as u32, 0)
        };
        if result != 0 {
            let name_end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            let owner = String::from_utf16_lossy(&name[..name_end]);
            return Err(format!("Windows 拒绝弹出，请关闭占用磁盘的程序后重试（错误 {result}，原因 {veto}：{owner}）。"));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn rename(_: &str, _: &str) -> Result<(), String> {
        Err("此平台暂不支持重命名磁盘。".into())
    }
    pub fn eject(_: &str) -> Result<(), String> {
        Err("此平台暂不支持弹出磁盘。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume() -> VolumeInfo {
        VolumeInfo {
            name: "CARD".into(),
            mount_point: "E:\\".into(),
            file_system: "exFAT".into(),
            total_bytes: 0,
            available_bytes: 0,
            is_removable: true,
            is_read_only: false,
            system_os: None,
            cloud_provider: None,
        }
    }

    #[test]
    fn only_volume_roots_can_be_mutated() {
        let volumes = [volume()];
        assert!(writable_menu_volume(&volumes, "e:/", false).is_ok());
        for path in ["E:\\DCIM", "E:\\..", "F:\\", ""] {
            assert!(writable_menu_volume(&volumes, path, false).is_err());
        }
    }

    #[test]
    fn protected_volumes_and_busy_jobs_are_rejected() {
        let mut v = volume();
        v.system_os = Some(koalacopy_vfs::SystemOs::Windows);
        assert!(writable_menu_volume(&[v.clone()], "E:\\", true).is_err());
        v.system_os = None;
        v.cloud_provider = Some(koalacopy_vfs::CloudProvider::Onedrive);
        assert!(writable_menu_volume(&[v.clone()], "E:\\", false).is_err());
        v.cloud_provider = None;
        v.is_removable = false;
        assert!(writable_menu_volume(&[v.clone()], "E:\\", true).is_err());
        v.is_removable = true;
        v.is_read_only = true;
        assert!(writable_menu_volume(&[v.clone()], "E:\\", false).is_err());
        assert!(writable_menu_volume(&[v], "E:\\", true).is_ok());
        assert!(require_idle(false).is_err());
    }

    #[test]
    fn validates_filesystem_limits_and_invalid_labels() {
        assert!(validate_label("Camera A001", "exFAT").is_ok());
        assert!(validate_label("abcdefghijkl", "exFAT").is_err());
        assert!(validate_label("abcdefghijkl", "NTFS").is_ok());
        assert!(validate_label(&"x".repeat(33), "NTFS").is_err());
        for label in ["", " leading", "trailing ", "a/b", "a\\b", "a\0b", "A:B"] {
            assert!(validate_label(label, "NTFS").is_err());
        }
    }

    #[test]
    fn lists_only_direct_payload_folders_in_name_order() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "zebra",
            "Alpha",
            "$RECYCLE.BIN",
            "System Volume Information",
            "ascmhl",
        ] {
            std::fs::create_dir(root.path().join(name)).unwrap();
        }
        std::fs::create_dir(root.path().join("Alpha/nested")).unwrap();
        std::fs::write(root.path().join("file.mov"), b"x").unwrap();
        let folders = read_folders(root.path()).unwrap();
        assert_eq!(
            folders.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["Alpha", "zebra"]
        );
        assert!(folders.iter().all(|f| Path::new(&f.path).is_absolute()));
        assert!(read_folders(&root.path().join("file.mov")).is_err());
    }

    #[test]
    fn missing_or_broken_mhl_never_reports_success() {
        let root = tempfile::tempdir().unwrap();
        let empty = verify_tree(root.path()).unwrap();
        assert!(empty.reports.is_empty());
        assert!(!empty.errors.is_empty());
        let manifest_dir = root.path().join("roll/ascmhl");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        std::fs::write(manifest_dir.join("ascmhl_chain.xml"), b"broken").unwrap();
        let broken = verify_tree(root.path()).unwrap();
        assert!(broken.reports.is_empty());
        assert!(!broken.errors.is_empty());
    }

    #[test]
    fn verifies_nested_manifests_and_exposes_corrupted_payloads() {
        use koalacopy_hash::{hash_bytes, HashAlgorithm};
        use koalacopy_mhl::{write_or_append_generation, MhlCreatorInfo, MhlFileRecord};
        let root = tempfile::tempdir().unwrap();
        for name in ["roll_a", "day/roll_b"] {
            let roll = root.path().join(name);
            std::fs::create_dir_all(&roll).unwrap();
            std::fs::write(roll.join("clip.mov"), b"camera payload").unwrap();
            let record = MhlFileRecord {
                rel_path: "clip.mov".into(),
                size_bytes: 14,
                mtime_unix_secs: 0,
                hashes: hash_bytes(b"camera payload", &[HashAlgorithm::Xxh64]).unwrap(),
            };
            write_or_append_generation(None, &roll, &[record], &MhlCreatorInfo::default()).unwrap();
        }
        let good = verify_tree(root.path()).unwrap();
        assert!(good.errors.is_empty(), "{:?}", good.errors);
        assert_eq!(good.reports.len(), 2);
        assert!(good.reports.iter().all(MhlVerifyReport::is_valid));
        std::fs::write(root.path().join("day/roll_b/clip.mov"), b"changed payload").unwrap();
        let bad = verify_tree(root.path()).unwrap();
        assert_eq!(bad.reports.len(), 2);
        assert_eq!(
            bad.reports
                .iter()
                .filter(|report| !report.is_valid())
                .count(),
            1
        );
    }

    #[test]
    fn mhl_without_checksums_or_with_escaping_paths_is_not_verified() {
        use koalacopy_mhl::{write_or_append_generation, MhlCreatorInfo, MhlFileRecord};
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("clip.mov"), b"x").unwrap();
        let record = MhlFileRecord {
            rel_path: "clip.mov".into(),
            size_bytes: 1,
            mtime_unix_secs: 0,
            hashes: Default::default(),
        };
        assert!(write_or_append_generation(
            None,
            root.path(),
            &[record],
            &MhlCreatorInfo::default()
        )
        .is_err());
        assert!(!root.path().join("ascmhl/ascmhl_chain.xml").exists());
        let report = verify_tree(root.path()).unwrap();
        assert!(report.reports.is_empty());
        assert!(!report.errors.is_empty());
        for path in [
            "../outside.mov",
            "/absolute.mov",
            "C:\\outside.mov",
            "..\\outside.mov",
            "",
        ] {
            assert!(checked_manifest_path(root.path(), path).is_err(), "{path}");
        }
        assert!(checked_manifest_path(root.path(), "clip.mov").is_ok());
    }
}
