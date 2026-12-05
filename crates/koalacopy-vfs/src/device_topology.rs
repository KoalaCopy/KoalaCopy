//! Conservative Windows storage topology. Disk numbers are used only to open a
//! query handle; they are NEVER returned as stable device identity.
//! https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-ioctl_volume_get_volume_disk_extents
//! https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddstor/ne-ntddstor-storage_identifier_type
//! https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-ioctl_disk_get_drive_layout_ex
//! VPD IDs identify logical units, NOT physical devices. Windows exposes each
//! NVMe namespace as PhysicalDrive. Group USB interfaces/LUNs by their physical
//! PnP entity, native SD by its unique card node, and NVMe by its subsystem.
//! Device-associated VPD aliases only merge groups; they never prove physicality.
//! https://learn.microsoft.com/windows/win32/fileio/working-with-nvme-devices
//! https://learn.microsoft.com/windows/win32/api/winioctl/ne-winioctl-storage_protocol_ata_data_type
//! https://learn.microsoft.com/windows-hardware/drivers/ddi/ata/ns-ata-_identify_device_data
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeviceTopology {
    pub classification: String,
    /// Aliases/shared failure groups for one device, never a replica count.
    pub physical_device_ids: Vec<String>,
    pub volume_id: Option<String>,
    pub file_system: Option<String>,
    pub volume_root: Option<String>,
    pub whole_device_volume: bool,
    pub is_system: bool,
    pub identity_method: String,
    pub reason: Option<String>,
    #[serde(default)]
    pub partition_layout: Option<crate::partition_layout::PartitionLayoutEvidence>,
}

pub fn inspect_device_topology(path: &Path) -> DeviceTopology {
    let mut topology = DeviceTopology {
        classification: "unknown".into(),
        identity_method: "unproven".into(),
        ..Default::default()
    };
    #[cfg(windows)]
    if let Err(error) = windows::inspect(path, &mut topology) {
        // Already validated logical-unit aliases may only merge groups even
        // when primary entity proof fails. Never promote unknown classification
        // from these aliases. Primary keys are published only after rechecks.
        topology.whole_device_volume = false;
        topology.identity_method = "unproven".into();
        if topology.classification == "known_local" {
            topology.classification = "unknown".into();
        }
        topology.reason = Some(error.to_string());
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        topology.reason =
            Some("physical storage identity is not implemented on this platform".into());
    }
    topology
}

// Parse only allocation-authority identifiers associated with the device itself.
// Vendor-specific, port, layout-signature and serial-only IDs remain unproven.
#[cfg(test)]
fn parse_device_identifier(bytes: &[u8]) -> Result<String, String> {
    parse_device_identifiers(bytes)?
        .into_iter()
        .next()
        .ok_or_else(|| "no usable device identifier".into())
}

fn parse_device_identifiers(bytes: &[u8]) -> Result<Vec<String>, String> {
    let declared = u32_at(bytes, 4).ok_or("short device-ID descriptor")? as usize;
    let bytes = bytes
        .get(..declared)
        .ok_or("truncated device-ID descriptor")?;
    let count = u32_at(bytes, 8).ok_or("short device-ID descriptor")? as usize;
    if count > 1024 {
        return Err("invalid identifier count".into());
    }
    let mut offset = 12usize;
    let mut ids = Vec::new();
    for index in 0..count {
        let header = bytes
            .get(offset..offset.checked_add(16).ok_or("identifier overflow")?)
            .ok_or("truncated identifier")?;
        let code = u32_at(header, 0).unwrap();
        let kind = u32_at(header, 4).unwrap();
        let length = u16::from_le_bytes([header[8], header[9]]) as usize;
        let next = u16::from_le_bytes([header[10], header[11]]) as usize;
        let association = u32_at(header, 12).unwrap();
        let data = bytes
            .get(offset + 16..offset + 16 + length)
            .ok_or("truncated identifier data")?;
        if association == 0
            && code == 1
            && ((kind == 2 && length == 8) || (kind == 3 && matches!(length, 8 | 16)))
            && data.iter().any(|byte| *byte != 0)
            && data.iter().any(|byte| *byte != 255)
        {
            ids.push(format!(
                "windows-vpd83-{kind}:{}",
                data.iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ));
        }
        if index + 1 < count {
            if next < 16 + length {
                return Err("invalid identifier next offset".into());
            }
            offset = offset
                .checked_add(next)
                .ok_or("identifier offset overflow")?;
        }
    }
    ids.sort();
    ids.dedup();
    ids.sort_by_key(|id| !id.starts_with("windows-vpd83-3:"));
    if ids.is_empty() {
        Err(
            "no device-associated EUI/NAA identifier; serial-only identity is not sufficient"
                .into(),
        )
    } else {
        Ok(ids)
    }
}
fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn require_direct_ata_bus(bus: i32) -> Result<(), String> {
    if matches!(bus, 3 | 11) {
        Ok(())
    } else {
        Err(
            "ATA physical proof requires direct ATA/SATA; other buses need their own entity proof"
                .into(),
        )
    }
}

fn ata_physical_identifier(
    bus: i32,
    vpd: &str,
    identify: &[u8],
    descriptor_text: &str,
) -> Result<String, String> {
    require_direct_ata_bus(bus)?;
    ata_hardware_identifier(vpd, identify, descriptor_text)
}

fn ata_hardware_identifier(
    vpd: &str,
    identify: &[u8],
    descriptor_text: &str,
) -> Result<String, String> {
    if identify.len() != 512 {
        return Err("incomplete ATA IDENTIFY data".into());
    }
    let word = |index: usize| u16::from_le_bytes([identify[index * 2], identify[index * 2 + 1]]);
    if word(0) & (0x8000 | 0x0004) != 0 || word(84) & 0xc100 != 0x4100 {
        return Err(
            "ATA IDENTIFY is incomplete, is packet-device data, or does not prove a supported WWN"
                .into(),
        );
    }
    let decode = |start: usize, len: usize| -> Result<String, String> {
        let bytes = identify[start..start + len]
            .chunks_exact(2)
            .flat_map(|pair| [pair[1], pair[0]])
            .collect::<Vec<_>>();
        if bytes
            .iter()
            .any(|byte| !byte.is_ascii_graphic() && *byte != b' ')
        {
            return Err("invalid ATA identity text".into());
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| "invalid ATA identity text")?
            .trim()
            .to_string();
        if text.len() < 4 || text.chars().all(|c| c == '0' || c == ' ') {
            return Err("empty or placeholder ATA identity".into());
        }
        Ok(text)
    };
    let serial = decode(20, 20)?;
    let model = decode(54, 40)?;
    let descriptor = format!("{descriptor_text} {serial} {model}").to_ascii_lowercase();
    reject_virtual_descriptor(&descriptor)?;
    let wwn = (108..112)
        .map(|index| format!("{:04x}", word(index)))
        .collect::<String>();
    if !wwn.starts_with('5')
        || wwn[1..].chars().all(|c| c == '0')
        || vpd != format!("windows-vpd83-3:{wwn}")
    {
        return Err("ATA hardware WWN does not match the device-associated VPD NAA".into());
    }
    Ok(format!("windows-ata-hardware-wwn:{wwn}"))
}

fn reject_virtual_descriptor(descriptor: &str) -> Result<(), String> {
    let descriptor = descriptor.to_ascii_lowercase();
    if [
        "virtual",
        "vmware",
        "vbox",
        "qemu",
        "bochs",
        "xen",
        "hyper-v",
        "parallels",
        "raid",
        "storage space",
        "microsoft",
        "msft",
        "amazon",
        "elastic block",
        "iscsi",
        "nvme-of",
    ]
    .iter()
    .any(|name| descriptor.contains(name))
    {
        return Err("virtual, emulated, or RAID descriptor is not physical-device proof".into());
    }
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        fs::{File, OpenOptions},
        io,
        mem::{offset_of, size_of},
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
        path::PathBuf,
    };
    use windows_sys::Win32::{
        Storage::FileSystem::*,
        System::{Ioctl::*, IO::DeviceIoControl},
    };
    fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }
    fn string(value: &[u16]) -> String {
        String::from_utf16_lossy(
            &value[..value.iter().position(|c| *c == 0).unwrap_or(value.len())],
        )
    }
    fn error(message: impl Into<String>) -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, message.into())
    }
    fn open_query(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.access_mode(0).share_mode(3);
        options.open(path)
    }
    fn ioctl(file: &File, code: u32, input: &[u8]) -> io::Result<Vec<u8>> {
        let mut capacity = 1024;
        while capacity <= 1024 * 1024 {
            let mut output = vec![0u8; capacity];
            let mut returned = 0;
            let success = unsafe {
                DeviceIoControl(
                    file.as_raw_handle(),
                    code,
                    if input.is_empty() {
                        std::ptr::null()
                    } else {
                        input.as_ptr().cast()
                    },
                    input.len() as u32,
                    output.as_mut_ptr().cast(),
                    output.len() as u32,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            if success != 0 {
                if returned as usize > output.len() {
                    return Err(error("invalid device response length"));
                }
                output.truncate(returned as usize);
                return Ok(output);
            }
            let failure = io::Error::last_os_error();
            if !matches!(failure.raw_os_error(), Some(122 | 234 | 24)) {
                return Err(failure);
            }
            capacity *= 2;
        }
        Err(error("device response exceeds bounded query capacity"))
    }
    fn property(file: &File, id: u32) -> io::Result<Vec<u8>> {
        let mut query = [0u8; 12];
        query[..4].copy_from_slice(&id.to_le_bytes());
        let initial = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &query)?;
        let size = u32_at(&initial, 4).ok_or_else(|| error("short storage descriptor"))? as usize;
        if size > initial.len() {
            return Err(error("truncated storage descriptor"));
        }
        Ok(initial)
    }
    fn ata_identify(file: &File) -> io::Result<Vec<u8>> {
        let base = offset_of!(STORAGE_PROPERTY_QUERY, AdditionalParameters);
        let header = size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>();
        let mut query = vec![0u8; base + header + 512];
        query[..4].copy_from_slice(&(StorageDeviceProtocolSpecificProperty as u32).to_le_bytes());
        let fields = [
            (
                offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolType),
                ProtocolTypeAta as u32,
            ),
            (
                offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, DataType),
                AtaDataTypeIdentify as u32,
            ),
            (
                offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataOffset),
                header as u32,
            ),
            (
                offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataLength),
                512,
            ),
        ];
        for (offset, value) in fields {
            query[base + offset..base + offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let response = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &query)?;
        let base = offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, ProtocolSpecificData);
        if u32_at(&response, base) != Some(ProtocolTypeAta as u32)
            || u32_at(&response, base + 4) != Some(AtaDataTypeIdentify as u32)
        {
            return Err(error("unexpected ATA IDENTIFY protocol response"));
        }
        let offset = u32_at(
            &response,
            base + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataOffset),
        )
        .ok_or_else(|| error("missing ATA data offset"))? as usize;
        let length = u32_at(
            &response,
            base + offset_of!(STORAGE_PROTOCOL_SPECIFIC_DATA, ProtocolDataLength),
        )
        .ok_or_else(|| error("missing ATA data length"))? as usize;
        if offset < header || length != 512 {
            return Err(error("invalid ATA IDENTIFY response bounds"));
        }
        response
            .get(base + offset..base + offset + length)
            .map(|bytes| bytes.to_vec())
            .ok_or_else(|| error("truncated ATA IDENTIFY response"))
    }
    fn descriptor_string(bytes: &[u8], field: usize) -> String {
        let Some(offset) = u32_at(bytes, field).map(|offset| offset as usize) else {
            return String::new();
        };
        if offset == 0 {
            return String::new();
        }
        let Some(value) = bytes.get(offset..) else {
            return String::new();
        };
        String::from_utf8_lossy(
            &value[..value
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(value.len())],
        )
        .into_owned()
    }

    #[derive(Debug, PartialEq, Eq)]
    struct PhysicalIdentity {
        keys: Vec<String>,
        method: String,
        scope_permitted: bool,
        notes: Vec<String>,
        pnp: Option<crate::pnp_identity::PnpDiskIdentity>,
    }

    fn only_present_media(
        pnp: &crate::pnp_identity::PnpDiskIdentity,
        expected_disk: u32,
    ) -> Result<bool, String> {
        if !pnp.complete_disk_inventory || !pnp.related_disk_numbers.contains(&expected_disk) {
            return Err("complete sibling-disk inventory is unavailable".into());
        }
        let mut present = Vec::new();
        for disk in &pnp.related_disk_numbers {
            let path = PathBuf::from(format!(r"\\.\PhysicalDrive{disk}"));
            let geometry = open_query(&path)
                .and_then(|file| ioctl(&file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[]));
            match geometry {
                Ok(bytes) => {
                    let length = i64_at(&bytes, offset_of!(DISK_GEOMETRY_EX, DiskSize))
                        .ok_or("truncated sibling disk geometry")?;
                    if length < 0 {
                        return Err("invalid sibling disk size".into());
                    }
                    if length > 0 {
                        present.push(*disk);
                    }
                }
                // A present reader slot explicitly reporting no media is not a
                // second card. A vanished device or permission error is unknown.
                Err(error) if matches!(error.raw_os_error(), Some(21 | 1112)) => {}
                Err(error) => {
                    return Err(format!("cannot confirm sibling media presence: {error}"))
                }
            }
        }
        Ok(present == [expected_disk])
    }

    #[allow(non_upper_case_globals)]
    fn physical_identity(
        physical: &File,
        disk: u32,
        bus: i32,
        descriptor_text: &str,
    ) -> io::Result<PhysicalIdentity> {
        use crate::pnp_identity::{inspect_disk_pnp, PnpEntityKind, PnpIdentityScope};
        reject_virtual_descriptor(descriptor_text).map_err(error)?;
        let identifiers = property(physical, StorageDeviceIdProperty as u32)
            .ok()
            .and_then(|bytes| parse_device_identifiers(&bytes).ok())
            .unwrap_or_default();
        let mut identity = PhysicalIdentity {
            keys: Vec::new(),
            method: String::new(),
            scope_permitted: true,
            notes: Vec::new(),
            pnp: None,
        };
        if matches!(bus, BusTypeAta | BusTypeSata) {
            let logical_id = identifiers
                .first()
                .ok_or_else(|| error("ATA requires a device-associated VPD identifier"))?;
            let identify = ata_identify(physical)?;
            identity.keys.push(
                ata_physical_identifier(bus, logical_id, &identify, descriptor_text)
                    .map_err(error)?,
            );
            identity.method = "windows_direct_ata_identify_wwn_with_matching_vpd83".into();
        } else {
            if !matches!(
                bus,
                BusTypeUsb | BusTypeSd | BusTypeMmc | BusTypeNvme | BusTypeScsi
            ) {
                return Err(error(
                    "this transport has no supported physical entity proof",
                ));
            }
            let pnp = inspect_disk_pnp(disk)?;
            match pnp.kind {
                PnpEntityKind::UsbEnclosure => {
                    if pnp.physical_device_ids.is_empty()
                        || pnp.identity_scope == PnpIdentityScope::Unknown
                    {
                        return Err(error(
                            "USB device has no confirmed physical entity/container",
                        ));
                    }
                    identity
                        .keys
                        .extend(pnp.physical_device_ids.iter().cloned());
                    identity.method = match pnp.identity_scope {
                        PnpIdentityScope::HardwareUnique => {
                            "windows_usb_unique_entity_and_container"
                        }
                        _ => "windows_usb_live_connection_container",
                    }
                    .into();
                    identity.notes.push(
                        "USB 按实体设备/读卡器整体分组；同一外壳的接口、槽位和 LUN 不算独立副本。"
                            .into(),
                    );
                    if pnp.identity_scope == PnpIdentityScope::LiveConnection {
                        identity.notes.push("此设备没有已确认的硬件唯一序列号，仅确认当前连接；重新连接后必须重新核验。".into());
                    }
                    // Optional, shared transport-independent aliases. Neither
                    // serial-only VPD nor a failed bridge query grants proof.
                    if let (Some(vpd), Ok(identify)) = (identifiers.first(), ata_identify(physical))
                    {
                        if let Ok(key) = ata_hardware_identifier(vpd, &identify, descriptor_text) {
                            identity.keys.push(key);
                        }
                    }
                    if let Ok(nvme) =
                        crate::nvme_identity::inspect_nvme_evidence(physical, descriptor_text)
                    {
                        identity.keys.extend(nvme.grouping_keys);
                        identity.scope_permitted &= nvme.whole_subsystem_scope_possible;
                    }
                }
                PnpEntityKind::NativeSdCard
                    if matches!(bus, BusTypeSd | BusTypeMmc | BusTypeScsi) =>
                {
                    if pnp.identity_scope != PnpIdentityScope::HardwareUnique
                        || pnp.physical_device_ids.is_empty()
                    {
                        return Err(error(
                            "native SD requires a bus-reported unique storage-card node",
                        ));
                    }
                    identity
                        .keys
                        .extend(pnp.physical_device_ids.iter().cloned());
                    identity.method = "windows_sd_unique_storage_card_pnp".into();
                    identity.notes.push("原生 SD 使用总线报告的唯一存储卡节点；控制器、插槽和型号本身不作为卡身份。".into());
                }
                PnpEntityKind::PciController if bus == BusTypeNvme && pnp.native_pci => {
                    let nvme =
                        crate::nvme_identity::inspect_nvme_evidence(physical, descriptor_text)
                            .map_err(error)?;
                    identity.keys.extend(nvme.grouping_keys);
                    identity
                        .keys
                        .extend(pnp.physical_device_ids.iter().cloned());
                    identity.method = "windows_nvme_identify_subsystem_with_pnp_pci".into();
                    identity.scope_permitted = nvme.whole_subsystem_scope_possible;
                    if !identity.scope_permitted {
                        identity.notes.push(
                            "NVMe 具有多个命名空间或多端口/控制器，单卷不能证明覆盖整个子系统。"
                                .into(),
                        );
                    }
                }
                _ => {
                    return Err(error(format!(
                        "physical entity is not proven for this transport: {}",
                        pnp.issues.join("; ")
                    )))
                }
            }
            match only_present_media(&pnp, disk) {
                Ok(true) => {}
                Ok(false) => {
                    identity.scope_permitted = false;
                    identity.notes.push(
                        "同一设备分组存在多个有介质的逻辑磁盘，单卷不能证明整卡范围。".into(),
                    );
                }
                Err(reason) => {
                    identity.scope_permitted = false;
                    identity.notes.push(reason);
                }
            }
            identity.pnp = Some(pnp);
        }
        // Logical-unit identifiers can only merge aliases. They never supply
        // the positive physical proof above and never increase a replica count.
        identity.keys.extend(identifiers);
        identity.keys.sort();
        identity.keys.dedup();
        Ok(identity)
    }

    fn i64_at(bytes: &[u8], offset: usize) -> Option<i64> {
        Some(i64::from_le_bytes(
            bytes.get(offset..offset + 8)?.try_into().ok()?,
        ))
    }
    #[allow(non_upper_case_globals)]
    pub(super) fn inspect(path: &Path, topology: &mut DeviceTopology) -> io::Result<()> {
        use crate::partition_layout::{
            finalize_partition_layout, query_partition_layout_snapshot,
            query_volume_partition_snapshot, PartitionLayoutBinding, PartitionLayoutStatus,
        };
        crate::reject_link_components(path)?;
        let absolute = std::path::absolute(path)?;
        let input = wide(absolute.as_os_str());
        let mut root = vec![0u16; 32768];
        if unsafe { GetVolumePathNameW(input.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let root_string = string(&root);
        topology.volume_root = Some(root_string.clone());
        let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
        if drive_type == 4 {
            topology.classification = "network".into();
            return Err(error(
                "network volumes do not prove independent physical copies",
            ));
        }
        if !matches!(drive_type, 2 | 3) {
            return Err(error("unsupported or unavailable volume type"));
        }
        let mut volume = [0u16; 128];
        if unsafe {
            GetVolumeNameForVolumeMountPointW(
                root.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let volume_name = string(&volume);
        topology.volume_id = Some(volume_name.clone());
        let mut filesystem = [0u16; 128];
        if unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        } != 0
        {
            topology.file_system = Some(string(&filesystem));
        }
        // Compare volume identity, not a drive-letter prefix: the Windows
        // system volume may be reached through a second mount point or GUID.
        let system = std::env::var_os("SystemRoot")
            .ok_or_else(|| error("cannot identify Windows system volume"))?;
        let system_input = wide(&system);
        let mut system_root = vec![0u16; 32768];
        let mut system_volume = [0u16; 128];
        if unsafe {
            GetVolumePathNameW(
                system_input.as_ptr(),
                system_root.as_mut_ptr(),
                system_root.len() as u32,
            )
        } == 0
            || unsafe {
                GetVolumeNameForVolumeMountPointW(
                    system_root.as_ptr(),
                    system_volume.as_mut_ptr(),
                    system_volume.len() as u32,
                )
            } == 0
        {
            return Err(error("cannot confirm Windows system-volume identity"));
        }
        topology.is_system = volume_name.eq_ignore_ascii_case(&string(&system_volume));
        for name in ["OneDrive", "OneDriveCommercial", "OneDriveConsumer"] {
            if std::env::var_os(name)
                .and_then(|path| std::fs::canonicalize(path).ok())
                .is_some_and(|cloud| absolute.starts_with(cloud))
            {
                topology.classification = "cloud".into();
                return Err(error(
                    "cloud-managed path is not counted as an independent local copy",
                ));
            }
        }
        let volume_file = open_query(Path::new(volume_name.trim_end_matches('\\')))?;
        let extents = ioctl(&volume_file, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[])?;
        if u32_at(&extents, 0) != Some(1) {
            return Err(error(
                "spanned or multiple-extent volume is not proven to be one physical disk",
            ));
        }
        let base = offset_of!(VOLUME_DISK_EXTENTS, Extents);
        let disk = u32_at(&extents, base + offset_of!(DISK_EXTENT, DiskNumber))
            .ok_or_else(|| error("short extent descriptor"))?;
        let offset = i64_at(&extents, base + offset_of!(DISK_EXTENT, StartingOffset))
            .ok_or_else(|| error("short extent descriptor"))?;
        let length = i64_at(&extents, base + offset_of!(DISK_EXTENT, ExtentLength))
            .ok_or_else(|| error("short extent descriptor"))?;
        let physical_path = PathBuf::from(format!(r"\\.\PhysicalDrive{disk}"));
        let physical = open_query(&physical_path)?;
        let descriptor = property(&physical, StorageDeviceProperty as u32)?;
        let bus = u32_at(&descriptor, offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType))
            .ok_or_else(|| error("missing bus type"))? as i32;
        // Preserve strictly parsed secondary aliases on a later rejection. An
        // unsupported/failed path can still reveal that two proven paths share
        // one device, but it can never count as a known independent replica.
        topology.physical_device_ids = property(&physical, StorageDeviceIdProperty as u32)
            .ok()
            .and_then(|bytes| parse_device_identifiers(&bytes).ok())
            .unwrap_or_default();
        topology.physical_device_ids.sort();
        if matches!(
            bus,
            BusTypeVirtual | BusTypeFileBackedVirtual | BusTypeSpaces | BusTypeRAID
        ) {
            topology.classification = "virtual".into();
            return Err(error(
                "RAID, Storage Spaces, and virtual devices are not counted",
            ));
        }
        if matches!(bus, BusTypeFibre | BusTypeiScsi) {
            topology.classification = "network".into();
            return Err(error("remote storage bus is not counted"));
        }
        let text = format!(
            "{} {}",
            descriptor_string(
                &descriptor,
                offset_of!(STORAGE_DEVICE_DESCRIPTOR, VendorIdOffset)
            ),
            descriptor_string(
                &descriptor,
                offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset)
            )
        );
        let identity = physical_identity(&physical, disk, bus, &text)?;
        // The EX layout control code is FILE_ANY_ACCESS. Reuse this query-only
        // handle; requesting GENERIC_READ would needlessly deny ordinary users.
        let layout_before = query_partition_layout_snapshot(&physical);
        let volume_partition_before = query_volume_partition_snapshot(&volume_file);
        // Query again through the held disk handle and the live interface map.
        // Disk numbers can be reused after removal, including empty reader LUNs.
        let repeated = physical_identity(&physical, disk, bus, &text)?;
        let physical_unchanged = identity == repeated
            && property(&physical, StorageDeviceProperty as u32)? == descriptor;
        let layout_after = query_partition_layout_snapshot(&physical);
        let volume_partition_after = query_volume_partition_snapshot(&volume_file);
        // Requery extents after resolving the stable ID to reject a remount race.
        let extent_unchanged =
            ioctl(&volume_file, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[])? == extents;
        let mut current_volume = [0u16; 128];
        let mount_unchanged = unsafe {
            GetVolumeNameForVolumeMountPointW(
                root.as_ptr(),
                current_volume.as_mut_ptr(),
                current_volume.len() as u32,
            )
        } != 0
            && string(&current_volume) == volume_name;
        let volume_partition_changed = matches!(
            (&volume_partition_before, &volume_partition_after),
            (Ok(before), Ok(after)) if before != after
        );
        let bindings_unchanged =
            physical_unchanged && extent_unchanged && mount_unchanged && !volume_partition_changed;
        let volume_query_error = volume_partition_before
            .as_ref()
            .err()
            .or_else(|| volume_partition_after.as_ref().err());
        let mut layout = finalize_partition_layout(
            layout_before,
            layout_after,
            PartitionLayoutBinding {
                expected_disk_number: disk,
                volume_offset: offset,
                volume_length: length,
                volume_partition: if volume_query_error.is_none() {
                    volume_partition_after.as_ref().ok().cloned()
                } else {
                    None
                },
                bindings_unchanged,
            },
        );
        // Missing query evidence is distinct from an observed device change.
        // Keep physical identity usable for normal copies, but never grant scope.
        if bindings_unchanged && layout.status != PartitionLayoutStatus::Changed {
            if let Some(failure) = volume_query_error {
                layout.status = match failure.raw_os_error() {
                    Some(5 | 1314) => PartitionLayoutStatus::PermissionDenied,
                    Some(1 | 50 | 87) => PartitionLayoutStatus::Unsupported,
                    _ if failure.kind() == io::ErrorKind::PermissionDenied => {
                        PartitionLayoutStatus::PermissionDenied
                    }
                    _ if failure.kind() == io::ErrorKind::InvalidData => {
                        PartitionLayoutStatus::Invalid
                    }
                    _ => PartitionLayoutStatus::Unavailable,
                };
                layout.error_code = failure.raw_os_error();
                layout.complete = false;
                layout.single_data_partition = false;
                layout.checked_twice = false;
                layout.binding_verified = false;
                layout.reason = Some(format!("卷分区信息查询失败，无法确认整卡范围：{failure}"));
            }
        }
        topology.partition_layout = Some(layout.clone());
        if !bindings_unchanged || layout.status == PartitionLayoutStatus::Changed {
            return Err(error(
                "device, volume, or partition binding changed during inspection",
            ));
        }
        topology.physical_device_ids = identity.keys;
        topology.classification = "known_local".into();
        topology.identity_method = identity.method;
        let mut notes = identity.notes;
        topology.whole_device_volume =
            identity.scope_permitted && layout.has_confirmed_single_partition();
        if let Some(reason) = layout.reason {
            notes.push(reason);
        }
        if !notes.is_empty() {
            topology.reason = Some(notes.join(" "));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn descriptor(kind: u32, association: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 36];
        bytes[4..8].copy_from_slice(&36u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&1u32.to_le_bytes());
        bytes[16..20].copy_from_slice(&kind.to_le_bytes());
        bytes[20..22].copy_from_slice(&8u16.to_le_bytes());
        bytes[24..28].copy_from_slice(&association.to_le_bytes());
        bytes[28..].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        bytes
    }
    #[test]
    fn rejects_port_vendor_and_malformed_ids_instead_of_using_disk_numbers() {
        assert!(parse_device_identifier(&descriptor(2, 0))
            .unwrap()
            .contains("0102030405060708"));
        assert!(parse_device_identifier(&descriptor(0, 0)).is_err());
        assert!(parse_device_identifier(&descriptor(2, 1)).is_err());
        assert!(parse_device_identifier(&descriptor(2, 0)[..30]).is_err());
    }
    fn identify_fixture(model: &str) -> Vec<u8> {
        let mut data = vec![0u8; 512];
        data[..2].copy_from_slice(&0x0040u16.to_le_bytes());
        data[168..170].copy_from_slice(&0x4100u16.to_le_bytes());
        for (index, value) in [0x5001u16, 0x0203, 0x0405, 0x0607].into_iter().enumerate() {
            data[216 + index * 2..218 + index * 2].copy_from_slice(&value.to_le_bytes());
        }
        for (start, len, text) in [(20usize, 20usize, "SERIAL-12345"), (54, 40, model)] {
            let mut field = vec![b' '; len];
            field[..text.len()].copy_from_slice(text.as_bytes());
            for (index, pair) in field.chunks_exact(2).enumerate() {
                data[start + index * 2] = pair[1];
                data[start + index * 2 + 1] = pair[0];
            }
        }
        data
    }
    #[test]
    fn ata_physical_proof_requires_matching_hardware_wwn_and_rejects_emulators() {
        let id = "windows-vpd83-3:5001020304050607";
        let data = identify_fixture("PHYSICAL SATA SSD");
        assert_eq!(
            ata_physical_identifier(11, id, &data, "Physical drive").unwrap(),
            "windows-ata-hardware-wwn:5001020304050607"
        );
        assert_eq!(
            ata_physical_identifier(3, id, &data, "Physical drive").unwrap(),
            ata_physical_identifier(11, id, &data, "Physical drive").unwrap()
        );
        assert!(
            ata_physical_identifier(11, "windows-vpd83-3:5001020304050608", &data, "").is_err()
        );
        assert!(
            ata_physical_identifier(11, id, &identify_fixture("VMWARE VIRTUAL SATA"), "").is_err()
        );
        assert!(ata_physical_identifier(11, id, &data[..500], "").is_err());
        let mut no_wwn = data.clone();
        no_wwn[168..170].fill(0);
        assert!(ata_physical_identifier(11, id, &no_wwn, "").is_err());
    }
    #[test]
    fn different_nvme_namespaces_or_usb_luns_are_not_two_physical_devices() {
        let data = identify_fixture("PHYSICAL SATA SSD");
        for bus in [17, 7, 10, 12, 13, 4] {
            let first = ata_physical_identifier(bus, "windows-vpd83-3:5001020304050607", &data, "");
            let second =
                ata_physical_identifier(bus, "windows-vpd83-3:5001020304050608", &data, "");
            assert!(
                first.is_err() && second.is_err(),
                "bus {bus} must remain unknown even with different logical-unit IDs"
            );
        }
    }
    #[cfg(windows)]
    #[test]
    fn system_volume_is_detected_through_its_guid_alias() {
        let system = std::env::var_os("SystemRoot").expect("Windows system path");
        let by_path = inspect_device_topology(Path::new(&system));
        assert!(by_path.is_system);
        let volume = by_path.volume_id.expect("system volume GUID");
        let by_guid = inspect_device_topology(Path::new(&volume));
        assert!(
            by_guid.is_system,
            "GUID alias must not hide the running system volume: {:?}",
            by_guid.reason
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_topology_probe_is_read_only_and_explains_unproven_hardware() {
        let topology = inspect_device_topology(&std::env::temp_dir());
        println!(
            "Native Windows topology: classification={}, method={}, physical_groups={}, reason={}",
            topology.classification,
            topology.identity_method,
            topology.physical_device_ids.len(),
            topology.reason.as_deref().unwrap_or("none")
        );
        if topology.classification == "known_local" {
            assert!(matches!(
                topology.identity_method.as_str(),
                "windows_direct_ata_identify_wwn_with_matching_vpd83"
                    | "windows_nvme_identify_subsystem_with_pnp_pci"
                    | "windows_usb_unique_entity_and_container"
                    | "windows_usb_live_connection_container"
                    | "windows_sd_unique_storage_card_pnp"
            ));
            assert!(!topology.physical_device_ids.is_empty());
            assert_eq!(
                topology
                    .physical_device_ids
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len(),
                topology.physical_device_ids.len()
            );
        } else {
            assert!(topology
                .reason
                .as_ref()
                .is_some_and(|reason| !reason.is_empty()));
            assert!(topology
                .physical_device_ids
                .iter()
                .all(|id| id.starts_with("windows-vpd83-")));
        }
    }
}
