use std::collections::HashSet;
use std::path::{Path, PathBuf};

use koalacopy_vfs::VolumeInfo;
use serde::{Deserialize, Serialize};

/// A camera payload directory discovered without recursively scanning the card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSourceCandidate {
    pub path: String,
    pub label: String,
}

/// Checks only known directory names at the root of each mounted, non-system,
/// non-cloud volume. Some USB/CFexpress readers report fixed disks, so the
/// removable flag is deliberately not a requirement. Missing/unreadable volumes
/// are skipped independently. This never reads media contents or follows links.
pub fn discover_camera_sources(volumes: &[VolumeInfo]) -> Vec<CameraSourceCandidate> {
    let mut candidates = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut used_labels = HashSet::new();

    for volume in volumes {
        if volume.system_os.is_some() || volume.cloud_provider.is_some() {
            continue;
        }
        let mount = Path::new(&volume.mount_point);
        let Ok(root) = mount.canonicalize() else {
            continue;
        };
        let directories = matching_directories(
            mount,
            &root,
            &[
                "DCIM", "PRIVATE", "M4ROOT", "XDROOT", "MP_ROOT", "AVCHD", "BPAV", "CONTENTS",
            ],
        );
        for directory in directories {
            let name = directory.file_name().unwrap().to_string_lossy();
            let recognized = match name.to_ascii_uppercase().as_str() {
                // Preserve the complete video container, including XML, proxies
                // and AVCHD metadata, instead of selecting only CLIP or STREAM.
                "PRIVATE" => {
                    !matching_directories(&directory, &root, &["M4ROOT", "AVCHD", "PANA_GRP"])
                        .is_empty()
                }
                "CONTENTS" => !matching_directories(&directory, &root, &["CLIPS001"]).is_empty(),
                _ => true,
            };
            if !recognized {
                continue;
            }
            // Re-check in case the card was unplugged during the probe. Resolve
            // aliases before deduplication, but keep the normal mounted path in
            // the UI (especially avoiding Windows' extended-length prefix).
            let Ok(canonical) = directory.canonicalize() else {
                continue;
            };
            if !canonical.starts_with(&root) || !seen_paths.insert(path_key(&canonical)) {
                continue;
            }

            let volume_name = label_component(&volume.name);
            let mount_name = mount_identifier(&volume.mount_point);
            let base = format!(
                "{}_{}_{}",
                if volume_name.is_empty() {
                    "Camera"
                } else {
                    &volume_name
                },
                if mount_name.is_empty() {
                    "Card"
                } else {
                    &mount_name
                },
                name,
            );
            let mut label = base.clone();
            let mut suffix = 2;
            while !used_labels.insert(label.to_lowercase()) {
                label = format!("{base}_{suffix}");
                suffix += 1;
            }
            candidates.push((
                path_key(&canonical),
                CameraSourceCandidate {
                    path: directory.to_string_lossy().into_owned(),
                    label,
                },
            ));
        }
    }
    // Nested mount aliases must not cause the same payload to be scheduled twice.
    candidates
        .into_iter()
        .filter(|(key, _)| {
            !seen_paths
                .iter()
                .any(|other| other != key && Path::new(key).starts_with(other))
        })
        .map(|(_, candidate)| candidate)
        .collect()
}

fn path_key(path: &Path) -> String {
    let key = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        key.to_lowercase()
    } else {
        key
    }
}

fn label_component(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars() {
        if character.is_alphanumeric() || character == '-' {
            result.push(character);
        } else if !result.is_empty() && !result.ends_with('_') {
            result.push('_');
        }
    }
    result.trim_end_matches('_').to_owned()
}

fn mount_identifier(mount: &str) -> String {
    let name = label_component(mount);
    if name.chars().count() <= 32 {
        return name;
    }
    // Keep unusual long Unix mount points readable and below common filename
    // limits, while retaining a stable identity derived from the complete path.
    let hash = mount
        .as_bytes()
        .iter()
        .fold(2_166_136_261_u32, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(16_777_619)
        });
    let tail: String = name
        .chars()
        .rev()
        .take(20)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{tail}-{hash:08x}")
}

/// Enumerate one directory level and inspect only matching names. Neither
/// unrelated folders nor the media inside a matching folder are traversed.
fn matching_directories(parent: &Path, root: &Path, names: &[&str]) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        if !names.iter().any(|name| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
        }) {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            // Includes junctions, not just symbolic links.
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
        }
        if path
            .canonicalize()
            .is_ok_and(|canonical| canonical.starts_with(root))
        {
            found.push(path);
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use koalacopy_vfs::{CloudProvider, SystemOs};

    fn volume(root: &Path) -> VolumeInfo {
        VolumeInfo {
            name: "NO NAME".into(),
            mount_point: root.to_string_lossy().into_owned(),
            file_system: "exFAT".into(),
            total_bytes: 128_000_000_000,
            available_bytes: 64_000_000_000,
            is_removable: true,
            is_read_only: false,
            system_os: None,
            cloud_provider: None,
        }
    }

    fn directories(root: &Path, names: &[&str]) {
        for name in names {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
    }

    fn relative_paths(root: &Path, sources: &[CameraSourceCandidate]) -> Vec<String> {
        sources
            .iter()
            .map(|source| {
                Path::new(&source.path)
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    #[test]
    fn sony_sd_keeps_stills_and_complete_video_container_without_overlap() {
        let root = tempfile::tempdir().unwrap();
        directories(
            root.path(),
            &[
                "DCIM/100MSDCF",
                "PRIVATE/M4ROOT/CLIP",
                "PRIVATE/M4ROOT/SUB",
                "PRIVATE/AVCHD/BDMV",
            ],
        );
        let sources = discover_camera_sources(&[volume(root.path())]);
        assert_eq!(relative_paths(root.path(), &sources), ["DCIM", "PRIVATE"]);
        assert_ne!(sources[0].label, sources[1].label);
        assert!(sources[0].label.ends_with("_DCIM"));
        assert!(sources[1].label.ends_with("_PRIVATE"));
    }

    #[test]
    fn fixed_and_read_only_readers_are_supported_and_path_case_is_preserved() {
        let root = tempfile::tempdir().unwrap();
        directories(root.path(), &["dcim/100MSDCF", "m4root/CLIP"]);
        let mut mounted = volume(root.path());
        mounted.is_removable = false;
        mounted.is_read_only = true;
        let sources = discover_camera_sources(&[mounted]);
        assert_eq!(relative_paths(root.path(), &sources), ["dcim", "m4root"]);
    }

    #[test]
    fn known_video_containers_are_kept_with_their_sidecars() {
        for folder in [
            "AVCHD",
            "MP_ROOT",
            "XDROOT",
            "BPAV",
            "CONTENTS/CLIPS001",
            "PRIVATE/PANA_GRP",
        ] {
            let root = tempfile::tempdir().unwrap();
            directories(root.path(), &[folder]);
            let sources = discover_camera_sources(&[volume(root.path())]);
            assert_eq!(
                relative_paths(root.path(), &sources),
                [folder.split('/').next().unwrap()]
            );
        }
    }

    #[test]
    fn system_and_cloud_disks_are_excluded_even_with_camera_directories() {
        let root = tempfile::tempdir().unwrap();
        directories(root.path(), &["DCIM", "PRIVATE/M4ROOT"]);
        let mut system = volume(root.path());
        system.system_os = Some(SystemOs::Windows);
        let mut cloud = volume(root.path());
        cloud.cloud_provider = Some(CloudProvider::GoogleDrive);
        assert!(discover_camera_sources(&[system, cloud]).is_empty());
    }

    #[test]
    fn unrelated_or_nested_backup_folders_and_files_are_not_sources() {
        let root = tempfile::tempdir().unwrap();
        directories(
            root.path(),
            &["Backup/DCIM", "PRIVATE/Documents", "CONTENTS/VIDEO"],
        );
        std::fs::write(root.path().join("DCIM"), b"not a directory").unwrap();
        let mut mounted = volume(root.path());
        mounted.name = "SONY Canon DJI".into();
        assert!(discover_camera_sources(&[mounted]).is_empty());
    }

    #[test]
    fn missing_volume_does_not_prevent_other_cards_and_repeated_mounts_are_deduplicated() {
        let root = tempfile::tempdir().unwrap();
        directories(root.path(), &["DCIM"]);
        let mounted = volume(root.path());
        let sources = discover_camera_sources(&[
            volume(&root.path().join("unplugged")),
            mounted.clone(),
            mounted,
        ]);
        assert_eq!(relative_paths(root.path(), &sources), ["DCIM"]);
    }

    #[test]
    fn identically_named_cards_have_distinct_labels() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        directories(first.path(), &["DCIM"]);
        directories(second.path(), &["DCIM"]);
        let sources = discover_camera_sources(&[volume(first.path()), volume(second.path())]);
        assert_eq!(sources.len(), 2);
        assert_ne!(sources[0].label, sources[1].label);
    }

    #[test]
    fn nested_mounts_do_not_duplicate_a_payload_directory() {
        let root = tempfile::tempdir().unwrap();
        directories(root.path(), &["DCIM/DCIM"]);
        let sources =
            discover_camera_sources(&[volume(&root.path().join("DCIM")), volume(root.path())]);
        assert_eq!(relative_paths(root.path(), &sources), ["DCIM"]);
    }

    #[cfg(unix)]
    #[test]
    fn external_and_internal_symlinks_are_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        directories(root.path(), &["PRIVATE", "Elsewhere/M4ROOT"]);
        directories(external.path(), &["DCIM"]);
        std::os::unix::fs::symlink(external.path().join("DCIM"), root.path().join("DCIM")).unwrap();
        std::os::unix::fs::symlink(
            root.path().join("Elsewhere/M4ROOT"),
            root.path().join("PRIVATE/M4ROOT"),
        )
        .unwrap();
        assert!(discover_camera_sources(&[volume(root.path())]).is_empty());
    }
}
