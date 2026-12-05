//! Read-only Windows disk-interface to physical PnP entity evidence.
//! Disk numbers are used only to join live interfaces, never as persistent IDs.

use std::collections::{BTreeSet, HashSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::Properties::{DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Ioctl::{
    GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PnpEntityKind {
    UsbEnclosure,
    NativeSdCard,
    PciController,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PnpIdentityScope {
    HardwareUnique,
    LiveConnection,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PnpDiskIdentity {
    pub(crate) kind: PnpEntityKind,
    pub(crate) identity_scope: PnpIdentityScope,
    pub(crate) physical_device_ids: Vec<String>,
    pub(crate) entity_instance_id: Option<String>,
    pub(crate) container_id: Option<String>,
    pub(crate) disk_instance_id: String,
    pub(crate) related_disk_numbers: Vec<u32>,
    pub(crate) complete_disk_inventory: bool,
    pub(crate) native_pci: bool,
    pub(crate) pci_instance_id: Option<String>,
    pub(crate) issues: Vec<String>,
}

const MAX_PROPERTY_BYTES: usize = 1024 * 1024;
const MAX_INTERFACES: u32 = 4096;
const MAX_ANCESTORS: usize = 64;
const SYSTEM_CONTAINER: &str = "00000000-0000-0000-ffff-ffffffffffff";
const ZERO_CONTAINER: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Clone, Debug, PartialEq, Eq)]
struct NodeEvidence {
    instance_id: String,
    hardware_ids: Vec<String>,
    compatible_ids: Vec<String>,
    service: Option<String>,
    description: Option<String>,
    capabilities: Option<u32>,
    container_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiskEvidence {
    disk_number: u32,
    interface_path: String,
    nodes: Vec<NodeEvidence>,
}

struct LiveDisk {
    file: File,
    evidence: DiskEvidence,
}

struct Snapshot {
    disks: Vec<LiveDisk>,
    interface_ids: Vec<(String, String)>,
    issues: Vec<String>,
}

/// A point-in-time PnP evidence query. No cached disk number or devnode is trusted.
/// Two full enumerations and retained interface handles detect ordinary hotplug
/// races. This is not a lease preventing subsequent removal or firmware spoofing.
pub(crate) fn inspect_disk_pnp(disk_number: u32) -> io::Result<PnpDiskIdentity> {
    for _ in 0..2 {
        let first = enumerate_disks()?;
        let second = enumerate_disks()?;
        if !snapshots_match(&first, &second) || !handles_still_match(&first) {
            continue;
        }
        let matches: Vec<_> = second
            .disks
            .iter()
            .filter(|disk| disk.evidence.disk_number == disk_number)
            .collect();
        if matches.len() != 1 {
            return Err(io::Error::other(format!(
                "disk {disk_number} has {} unambiguous current PnP interface mappings; {}",
                matches.len(),
                second.issues.join("; ")
            )));
        }
        let mut result = classify_nodes(&matches[0].evidence.nodes);
        result.complete_disk_inventory = second.issues.is_empty();
        result.issues.extend(second.issues);
        // Alias intersections are transitive: a composite device may expose a
        // hardware ID on one function and only a common container on another.
        let identities: Vec<_> = second
            .disks
            .iter()
            .map(|disk| {
                (
                    disk.evidence.disk_number,
                    inventory_identity(&disk.evidence.nodes),
                )
            })
            .collect();
        result.related_disk_numbers = related_disks(disk_number, &identities);
        if result.related_disk_numbers.len() > 1 {
            result.issues.push(format!(
                "the same PnP entity exposes {} current disk interfaces (LUNs or slots)",
                result.related_disk_numbers.len()
            ));
        }
        return Ok(result);
    }
    Err(io::Error::other(
        "disk PnP mapping changed during the read-only query; retry after topology settles",
    ))
}

fn unknown(nodes: &[NodeEvidence], reason: impl Into<String>) -> PnpDiskIdentity {
    PnpDiskIdentity {
        kind: PnpEntityKind::Unknown,
        identity_scope: PnpIdentityScope::Unknown,
        physical_device_ids: Vec::new(),
        entity_instance_id: None,
        container_id: None,
        disk_instance_id: nodes
            .first()
            .map(|n| n.instance_id.clone())
            .unwrap_or_default(),
        related_disk_numbers: Vec::new(),
        complete_disk_inventory: false,
        native_pci: false,
        pci_instance_id: None,
        issues: vec![reason.into()],
    }
}

fn classify_nodes(nodes: &[NodeEvidence]) -> PnpDiskIdentity {
    if nodes.is_empty() {
        return unknown(nodes, "no disk devnode ancestry was obtained");
    }
    if let Some(node) = nodes.iter().find(|node| virtual_or_remote(node)) {
        return unknown(
            nodes,
            format!(
                "virtual, remote, RAID, or synthetic ancestry: {}",
                node.instance_id
            ),
        );
    }
    // USB must win over SD/model strings and a PCI USB host further up the tree.
    if nodes.iter().any(|node| {
        node.instance_id.starts_with("USB\\") || node.instance_id.starts_with("USBSTOR\\")
    }) {
        if !nearest_pci_has_class(nodes, "0C03") {
            return unknown(nodes, "USB storage has no positively identified local PCI USB host (class 0C03); software/root redirectors and ACPI-only hosts are unsupported");
        }
        let Some(entity) = nodes.iter().find(|node| usb_physical_node(node)) else {
            return unknown(nodes, "USB storage has no independently identified physical USB parent; USBSTOR/interface/port IDs are insufficient");
        };
        if is_usb_hub(entity) {
            return unknown(
                nodes,
                "a USB hub cannot substitute for the missing storage enclosure identity",
            );
        }
        let unique = entity
            .capabilities
            .is_some_and(|value| value & CM_DEVCAP_UNIQUEID != 0);
        let container = usable_container(entity.container_id.as_deref());
        if !unique && container.is_none() {
            return unknown(nodes, "USB parent has neither bus-confirmed unique hardware identity nor a usable live container; a generated port instance is insufficient");
        }
        let mut result = unknown(nodes, "");
        result.issues.clear();
        result.kind = PnpEntityKind::UsbEnclosure;
        result.entity_instance_id = Some(entity.instance_id.clone());
        result.container_id = container.clone();
        result.identity_scope = if unique {
            PnpIdentityScope::HardwareUnique
        } else {
            PnpIdentityScope::LiveConnection
        };
        if unique {
            result
                .physical_device_ids
                .push(format!("windows-usb-unique:{}", entity.instance_id));
        }
        if let Some(container) = container {
            result
                .physical_device_ids
                .push(format!("windows-pnp-container:{container}"));
        }
        if !unique {
            result.issues.push("USB container identifies this live connection only; no hardware-unique serial was proved and reconnect/port changes require a fresh query".into());
        }
        result.issues.push("USB identity groups the entire enclosure/reader, including every exposed LUN/interface/slot; it does not identify the inserted medium".into());
        result.physical_device_ids.sort();
        return result;
    }
    if let Some(entity) = nodes.iter().find(|node| native_sd_memory_node(node)) {
        if !nearest_pci_has_class(nodes, "0805") {
            return unknown(nodes, "native SD card has no positively identified local PCI SD host (class 0805); software and ACPI-only SD/MMC hosts are unsupported");
        }
        if !entity
            .capabilities
            .is_some_and(|value| value & CM_DEVCAP_UNIQUEID != 0)
        {
            return unknown(nodes, "native SD memory devnode lacks bus-confirmed UniqueID; model, host, and slot are not a unique card identity");
        }
        let mut result = unknown(nodes, "");
        result.kind = PnpEntityKind::NativeSdCard;
        result.identity_scope = PnpIdentityScope::HardwareUnique;
        result.entity_instance_id = Some(entity.instance_id.clone());
        result.container_id = usable_container(entity.container_id.as_deref());
        result
            .physical_device_ids
            .push(format!("windows-sd-card-unique:{}", entity.instance_id));
        if let Some(container) = &result.container_id {
            result
                .physical_device_ids
                .push(format!("windows-pnp-container:{container}"));
        }
        result.physical_device_ids.sort();
        result.issues = vec!["SD memory card identity relies on the native SD bus UniqueID capability and card devnode; raw CID bytes were not queried".into()];
        return result;
    }
    // Never treat an SDIO device, an SD host controller, or PCI location as a card.
    if nodes
        .iter()
        .any(|node| node.instance_id.starts_with("SD\\"))
    {
        return unknown(
            nodes,
            "SD ancestry is not a uniquely identified native SD memory card",
        );
    }
    if let Some(pci) = nodes.iter().find(|node| pci_node(node)) {
        if !pci
            .hardware_ids
            .iter()
            .chain(&pci.compatible_ids)
            .any(|id| id == "PCI\\CC_010802" || id.split('&').any(|part| part == "CC_010802"))
        {
            return unknown(
                nodes,
                "nearest PCI ancestor does not prove an NVMe class 010802 controller",
            );
        }
        let mut result = unknown(nodes, "PCI ancestry alone is not a physical storage identity; require NVMe controller/subsystem Identify evidence");
        result.kind = PnpEntityKind::PciController;
        result.native_pci = true;
        result.pci_instance_id = Some(pci.instance_id.clone());
        result.entity_instance_id = Some(pci.instance_id.clone());
        // Container can help merge transport aliases but is not an independent
        // controller identity, so keep physical_device_ids empty here.
        result.container_id = usable_container(pci.container_id.as_deref());
        return result;
    }
    unknown(nodes, "no supported USB entity, unique native SD memory card, or direct PCI NVMe controller ancestry")
}

fn usable_container(value: Option<&str>) -> Option<String> {
    let value = value?
        .trim_matches(|c| c == '{' || c == '}')
        .to_ascii_lowercase();
    let bytes = value.as_bytes();
    if value.len() != 36
        || value == SYSTEM_CONTAINER
        || value == ZERO_CONTAINER
        || !bytes.iter().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return None;
    }
    Some(value)
}

fn component<'a>(id: &'a str, prefix: &str, digits: usize) -> Option<&'a str> {
    id.split('&').find_map(|part| {
        let value = part.strip_prefix(prefix)?;
        (value.len() == digits && value.bytes().all(|b| b.is_ascii_hexdigit())).then_some(value)
    })
}

fn usb_physical_node(node: &NodeEvidence) -> bool {
    let parts: Vec<_> = node.instance_id.split('\\').collect();
    parts.len() == 3
        && parts[0] == "USB"
        && !parts[2].is_empty()
        && component(parts[1], "VID_", 4).is_some()
        && component(parts[1], "PID_", 4).is_some()
        && !parts[1].split('&').any(|p| p.starts_with("MI_"))
}

fn is_usb_hub(node: &NodeEvidence) -> bool {
    node.service
        .as_deref()
        .is_some_and(|s| matches!(s, "USBHUB" | "USBHUB3"))
        || node
            .compatible_ids
            .iter()
            .any(|id| id.starts_with("USB\\CLASS_09"))
}

fn native_sd_memory_node(node: &NodeEvidence) -> bool {
    let parts: Vec<_> = node.instance_id.split('\\').collect();
    parts.len() == 3
        && parts[0] == "SD"
        && !parts[2].is_empty()
        && component(parts[1], "VID_", 2).is_some()
        && component(parts[1], "OID_", 4).is_some()
        && parts[1].split('&').any(|p| p.starts_with("PID_"))
        && node
            .compatible_ids
            .iter()
            .any(|id| id == "SD\\CLASS_STORAGE")
}

fn pci_node(node: &NodeEvidence) -> bool {
    let Some(component_string) = node
        .instance_id
        .strip_prefix("PCI\\")
        .and_then(|s| s.split('\\').next())
    else {
        return false;
    };
    component(component_string, "VEN_", 4).is_some()
        && component(component_string, "DEV_", 4).is_some()
}

fn nearest_pci_has_class(nodes: &[NodeEvidence], class: &str) -> bool {
    nodes
        .iter()
        .find(|node| pci_node(node))
        .is_some_and(|node| {
            node.hardware_ids
                .iter()
                .chain(&node.compatible_ids)
                .any(|id| {
                    id.strip_prefix("PCI\\").is_some_and(|id| {
                        id.split('&').any(|part| {
                            part.strip_prefix("CC_").is_some_and(|value| {
                                (value.len() == 4 || value.len() == 6)
                                    && value.bytes().all(|b| b.is_ascii_hexdigit())
                                    && value.starts_with(class)
                            })
                        })
                    })
                })
        })
}

fn virtual_or_remote(node: &NodeEvidence) -> bool {
    let id = &node.instance_id;
    if [
        "VMBUS\\",
        "SWD\\",
        "ROOT\\VHD",
        "ROOT\\SPACEPORT",
        "ROOT\\VIRTUAL",
        "ROOT\\ISCSI",
        "ROOT\\STORAGE",
        "ROOT\\VMWARE",
        "ROOT\\VBOX",
        "ROOT\\USBIP",
        "ROOT\\VHCI",
        "ROOT\\USBREDIR",
        "ROOT\\TCPUSB",
        "ROOT\\RDP",
    ]
    .iter()
    .any(|prefix| id.starts_with(prefix))
    {
        return true;
    }
    if node.service.as_deref().is_some_and(|s| {
        [
            "VHDMP",
            "SPACEPORT",
            "STORVSC",
            "VMBUS",
            "MSISCSI",
            "ISCSIPRT",
            "VIOSTOR",
            "VIRTIO_SCSI",
            "STORAHCI_RAID",
            "RDPDR",
        ]
        .contains(&s)
            || ["USBIP", "VHCI", "USBREDIR", "TCPUSB"]
                .iter()
                .any(|prefix| s.contains(prefix))
    }) {
        return true;
    }
    let signals = node
        .hardware_ids
        .iter()
        .chain(&node.compatible_ids)
        .map(String::as_str)
        .chain(node.description.as_deref())
        .chain(std::iter::once(id.as_str()));
    if signals.into_iter().any(|s| {
        [
            "VIRTUAL",
            "VMWARE",
            "QEMU",
            "VBOX",
            "VIRTIO",
            "XEN",
            "ELASTIC BLOCK",
            "ISCSI",
            "NVME-OF",
            "NVMEOF",
            " RAID",
            "USBIP",
            "USB/IP",
            "VHCI",
            "USBREDIR",
            "TCPUSB",
            "RDPDR",
        ]
        .iter()
        .any(|mark| s.contains(mark))
    }) {
        return true;
    }
    if let Some(parts) = id.strip_prefix("PCI\\").and_then(|s| s.split('\\').next()) {
        if component(parts, "VEN_", 4).is_some_and(|vendor| {
            [
                "1AF4", "1B36", "15AD", "80EE", "5853", "1414", "1D0F", "1AE0", "1234", "0000",
                "FFFF",
            ]
            .contains(&vendor)
        }) {
            return true;
        }
    }
    false
}

/// Only for conservative sibling inventory, never returned as positive identity.
/// A rejected LUN still occupies the same enclosure/controller and must not
/// disappear from whole-device scope just because it cannot count as a replica.
fn inventory_identity(nodes: &[NodeEvidence]) -> PnpDiskIdentity {
    let mut identity = classify_nodes(nodes);
    if identity.kind != PnpEntityKind::Unknown {
        return identity;
    }
    let entity = if nodes.iter().any(|node| {
        node.instance_id.starts_with("USB\\") || node.instance_id.starts_with("USBSTOR\\")
    }) {
        nodes.iter().find(|node| usb_physical_node(node))
    } else {
        nodes
            .iter()
            .find(|node| native_sd_memory_node(node))
            .or_else(|| nodes.iter().find(|node| pci_node(node)))
    };
    if let Some(entity) = entity {
        identity.entity_instance_id = Some(entity.instance_id.clone());
        identity.container_id = usable_container(entity.container_id.as_deref());
        if let Some(container) = &identity.container_id {
            identity
                .physical_device_ids
                .push(format!("windows-pnp-container:{container}"));
        }
    }
    identity
}

fn related_disks(target: u32, identities: &[(u32, PnpDiskIdentity)]) -> Vec<u32> {
    let mut members = BTreeSet::from([target]);
    let mut aliases = BTreeSet::new();
    let mut entities = BTreeSet::new();
    loop {
        let previous = (members.len(), aliases.len(), entities.len());
        for (number, identity) in identities {
            let related = members.contains(number)
                || identity
                    .physical_device_ids
                    .iter()
                    .any(|id| aliases.contains(id))
                || identity
                    .entity_instance_id
                    .as_ref()
                    .is_some_and(|id| entities.contains(id));
            if related {
                members.insert(*number);
                aliases.extend(identity.physical_device_ids.iter().cloned());
                if let Some(entity) = &identity.entity_instance_id {
                    entities.insert(entity.clone());
                }
            }
        }
        if (members.len(), aliases.len(), entities.len()) == previous {
            break;
        }
    }
    members.into_iter().collect()
}

fn snapshots_match(first: &Snapshot, second: &Snapshot) -> bool {
    first.interface_ids == second.interface_ids
        && first.issues == second.issues
        && first
            .disks
            .iter()
            .map(|d| &d.evidence)
            .eq(second.disks.iter().map(|d| &d.evidence))
}

fn handles_still_match(snapshot: &Snapshot) -> bool {
    snapshot
        .disks
        .iter()
        .all(|disk| query_disk_number(&disk.file).ok() == Some(disk.evidence.disk_number))
}

struct DeviceInfoSet(HDEVINFO);
impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn enumerate_disks() -> io::Result<Snapshot> {
    let set = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_DISK,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if set == -1 {
        return Err(io::Error::last_os_error());
    }
    let set = DeviceInfoSet(set);
    let mut snapshot = Snapshot {
        disks: Vec::new(),
        interface_ids: Vec::new(),
        issues: Vec::new(),
    };
    for index in 0..MAX_INTERFACES {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(
                set.0,
                null(),
                &GUID_DEVINTERFACE_DISK,
                index,
                &mut interface,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                snapshot
                    .disks
                    .sort_by(|a, b| a.evidence.interface_path.cmp(&b.evidence.interface_path));
                snapshot.interface_ids.sort();
                snapshot.issues.sort();
                return Ok(snapshot);
            }
            return Err(error);
        }
        let (path, devinst) = interface_detail(set.0, &interface)?;
        let instance = device_id(devinst)?;
        snapshot.interface_ids.push((path.clone(), instance));
        let opened = (|| {
            let file = OpenOptions::new()
                .access_mode(0)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&path)?;
            let number = query_disk_number(&file)?;
            let nodes = read_ancestry(devinst)?;
            if query_disk_number(&file)? != number || device_id(devinst)? != nodes[0].instance_id {
                return Err(io::Error::other(
                    "disk mapping changed while reading ancestry",
                ));
            }
            Ok(LiveDisk {
                file,
                evidence: DiskEvidence {
                    disk_number: number,
                    interface_path: path.clone(),
                    nodes,
                },
            })
        })();
        match opened {
            Ok(disk) => snapshot.disks.push(disk),
            Err(error) => snapshot.issues.push(format!(
                "cannot completely inventory disk interface {path}: {error}"
            )),
        }
    }
    Err(io::Error::other(
        "disk interface enumeration exceeded its bounded limit",
    ))
}

fn interface_detail(
    set: HDEVINFO,
    interface: &SP_DEVICE_INTERFACE_DATA,
) -> io::Result<(String, u32)> {
    let mut required = 0;
    let status = unsafe {
        SetupDiGetDeviceInterfaceDetailW(set, interface, null_mut(), 0, &mut required, null_mut())
    };
    if status != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || required < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32
        || required as usize > MAX_PROPERTY_BYTES
    {
        return Err(io::Error::other("invalid disk interface detail size"));
    }
    // usize backing ensures alignment of the Windows detail structure on x64.
    let mut buffer = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    let detail = buffer
        .as_mut_ptr()
        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    unsafe {
        (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
    }
    let mut info = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    if unsafe {
        SetupDiGetDeviceInterfaceDetailW(set, interface, detail, required, null_mut(), &mut info)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let offset = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
    let units = unsafe {
        std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
            (required as usize - offset) / 2,
        )
    };
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .ok_or_else(|| io::Error::other("unterminated disk interface path"))?;
    let path = String::from_utf16(&units[..end])
        .map_err(|_| io::Error::other("invalid disk interface UTF-16"))?;
    if !path.starts_with("\\\\?\\") {
        return Err(io::Error::other("invalid disk interface path prefix"));
    }
    Ok((path, info.DevInst))
}

fn query_disk_number(file: &File) -> io::Result<u32> {
    let mut number = STORAGE_DEVICE_NUMBER::default();
    let mut bytes = 0;
    if unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            null(),
            0,
            (&mut number as *mut STORAGE_DEVICE_NUMBER).cast(),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            &mut bytes,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // FILE_DEVICE_DISK = 0x7; partition interfaces are not disk interfaces.
    if bytes < size_of::<STORAGE_DEVICE_NUMBER>() as u32
        || number.DeviceType != 7
        || number.DeviceNumber == u32::MAX
    {
        return Err(io::Error::other(
            "interface did not return a valid disk device number",
        ));
    }
    Ok(number.DeviceNumber)
}

fn cm_error(operation: &str, code: u32) -> io::Error {
    io::Error::other(format!("{operation} failed with CONFIGRET 0x{code:08x}"))
}

fn device_id(devinst: u32) -> io::Result<String> {
    let mut length = 0;
    let status = unsafe { CM_Get_Device_ID_Size(&mut length, devinst, 0) };
    if status != CR_SUCCESS {
        return Err(cm_error("CM_Get_Device_ID_Size", status));
    }
    if length == 0 || length as usize > MAX_PROPERTY_BYTES / 2 {
        return Err(io::Error::other("invalid device instance ID length"));
    }
    let mut units = vec![0u16; length as usize + 1];
    let status = unsafe { CM_Get_Device_IDW(devinst, units.as_mut_ptr(), units.len() as u32, 0) };
    if status != CR_SUCCESS {
        return Err(cm_error("CM_Get_Device_IDW", status));
    }
    if units[length as usize] != 0 || units[..length as usize].contains(&0) {
        return Err(io::Error::other("invalid device instance ID terminator"));
    }
    String::from_utf16(&units[..length as usize])
        .map(|s| s.to_ascii_uppercase())
        .map_err(|_| io::Error::other("invalid device instance ID UTF-16"))
}

fn registry_property(
    devinst: u32,
    property: u32,
    expected_type: u32,
) -> io::Result<Option<Vec<u8>>> {
    let mut data_type = 0;
    let mut length = 0;
    let status = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            devinst,
            property,
            &mut data_type,
            null_mut(),
            &mut length,
            0,
        )
    };
    if status == CR_NO_SUCH_VALUE {
        return Ok(None);
    }
    if status != CR_BUFFER_SMALL && status != CR_SUCCESS {
        return Err(cm_error("CM_Get_DevNode_Registry_PropertyW size", status));
    }
    if length == 0 || length as usize > MAX_PROPERTY_BYTES {
        return Err(io::Error::other("invalid PnP registry property length"));
    }
    let mut buffer = vec![0u8; length as usize];
    let status = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            devinst,
            property,
            &mut data_type,
            buffer.as_mut_ptr().cast(),
            &mut length,
            0,
        )
    };
    if status != CR_SUCCESS {
        return Err(cm_error("CM_Get_DevNode_Registry_PropertyW", status));
    }
    if data_type != expected_type || length as usize > buffer.len() {
        return Err(io::Error::other(
            "PnP property returned an unexpected type or size",
        ));
    }
    buffer.truncate(length as usize);
    Ok(Some(buffer))
}

fn string_property(devinst: u32, property: u32, multiple: bool) -> io::Result<Vec<String>> {
    let Some(bytes) = registry_property(devinst, property, if multiple { 7 } else { 1 })? else {
        return Ok(Vec::new());
    };
    if bytes.len() % 2 != 0 || bytes.len() < 2 {
        return Err(io::Error::other("malformed UTF-16 PnP property"));
    }
    let units: Vec<_> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    if units.last() != Some(&0) {
        return Err(io::Error::other("unterminated PnP string property"));
    }
    let mut output = Vec::new();
    for text in units.split(|&c| c == 0).filter(|s| !s.is_empty()) {
        output.push(
            String::from_utf16(text)
                .map_err(|_| io::Error::other("invalid PnP UTF-16"))?
                .to_ascii_uppercase(),
        );
    }
    if !multiple && output.len() > 1 {
        return Err(io::Error::other(
            "multiple strings returned for single PnP string property",
        ));
    }
    Ok(output)
}

fn container_property(devinst: u32) -> io::Result<Option<String>> {
    let mut data_type = 0;
    let mut bytes = [0u8; 16];
    let mut length = bytes.len() as u32;
    let status = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            &DEVPKEY_Device_ContainerId,
            &mut data_type,
            bytes.as_mut_ptr(),
            &mut length,
            0,
        )
    };
    if status == CR_NO_SUCH_VALUE {
        return Ok(None);
    }
    if status != CR_SUCCESS {
        return Err(cm_error("CM_Get_DevNode_PropertyW ContainerId", status));
    }
    if data_type != DEVPROP_TYPE_GUID || length != 16 {
        return Err(io::Error::other(
            "invalid ContainerId property type or size",
        ));
    }
    Ok(Some(format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
        u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )))
}

fn read_ancestry(mut devinst: u32) -> io::Result<Vec<NodeEvidence>> {
    let mut nodes = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..MAX_ANCESTORS {
        if !seen.insert(devinst) {
            return Err(io::Error::other("PnP ancestry contains a cycle"));
        }
        let instance_id = device_id(devinst)?;
        let mut status_flags = 0;
        let mut problem = 0;
        let status = unsafe { CM_Get_DevNode_Status(&mut status_flags, &mut problem, devinst, 0) };
        if status != CR_SUCCESS {
            return Err(cm_error("CM_Get_DevNode_Status", status));
        }
        if status_flags
            & (DN_HAS_PROBLEM
                | DN_DEVICE_DISCONNECTED
                | DN_WILL_BE_REMOVED
                | DN_QUERY_REMOVE_ACTIVE
                | DN_QUERY_REMOVE_PENDING)
            != 0
            || (nodes.is_empty() && status_flags & DN_STARTED == 0)
        {
            return Err(io::Error::other(format!("devnode is not stable/started: {instance_id}, flags {status_flags:#x}, problem {problem}")));
        }
        let capabilities = registry_property(devinst, CM_DRP_CAPABILITIES, 4)?
            .map(|bytes| {
                <[u8; 4]>::try_from(bytes.as_slice())
                    .map(u32::from_le_bytes)
                    .map_err(|_| io::Error::other("invalid capabilities length"))
            })
            .transpose()?;
        nodes.push(NodeEvidence {
            instance_id: instance_id.clone(),
            hardware_ids: string_property(devinst, CM_DRP_HARDWAREID, true)?,
            compatible_ids: string_property(devinst, CM_DRP_COMPATIBLEIDS, true)?,
            service: string_property(devinst, CM_DRP_SERVICE, false)?
                .into_iter()
                .next(),
            description: string_property(devinst, CM_DRP_DEVICEDESC, false)?
                .into_iter()
                .next(),
            capabilities,
            container_id: container_property(devinst)?,
        });
        if instance_id == "HTREE\\ROOT\\0" {
            return Ok(nodes);
        }
        let mut parent = 0;
        let status = unsafe { CM_Get_Parent(&mut parent, devinst, 0) };
        if status != CR_SUCCESS {
            return Err(cm_error("CM_Get_Parent before root", status));
        }
        devinst = parent;
    }
    Err(io::Error::other("PnP ancestry exceeded its bounded limit"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTAINER_A: &str = "9ad83401-90d4-465b-a82c-63fe05514f11";
    const CONTAINER_B: &str = "5d159cf4-337f-48f6-9842-a023fb10e47b";

    fn node(id: &str) -> NodeEvidence {
        NodeEvidence {
            instance_id: id.to_ascii_uppercase(),
            hardware_ids: vec![],
            compatible_ids: vec![],
            service: None,
            description: None,
            capabilities: Some(0),
            container_id: None,
        }
    }

    fn usb(serial: &str, container: &str, unique: bool) -> NodeEvidence {
        let mut evidence = node(&format!("USB\\VID_1234&PID_5678\\{serial}"));
        evidence.capabilities = Some(if unique { CM_DEVCAP_UNIQUEID } else { 0 });
        evidence.container_id = Some(container.into());
        evidence
    }

    fn sd(serial: &str, unique: bool) -> NodeEvidence {
        let mut evidence = node(&format!("SD\\VID_03&OID_5344&PID_MEDIA&REV_8.0\\{serial}"));
        evidence.compatible_ids = vec!["SD\\CLASS_STORAGE".into()];
        evidence.capabilities = Some(if unique { CM_DEVCAP_UNIQUEID } else { 0 });
        evidence
    }

    fn nvme() -> NodeEvidence {
        let mut evidence = node("PCI\\VEN_144D&DEV_A80A&SUBSYS_A801144D&REV_00\\4&1234&0&0000");
        evidence.compatible_ids = vec!["PCI\\CC_010802".into()];
        evidence
    }

    fn usb_host() -> NodeEvidence {
        let mut evidence = node("PCI\\VEN_8086&DEV_7EC0\\3&LOCATION&0&A0");
        evidence.compatible_ids = vec!["PCI\\CC_0C0330".into()];
        evidence
    }

    fn sd_host() -> NodeEvidence {
        let mut evidence = node("PCI\\VEN_10EC&DEV_522A\\3&LOCATION&0&B0");
        evidence.compatible_ids = vec!["PCI\\CC_080501".into()];
        evidence
    }

    #[test]
    fn usb_luns_and_composite_interfaces_share_physical_aliases() {
        let first = classify_nodes(&[
            node("USBSTOR\\DISK&VEN_READER\\A&0"),
            node("USB\\VID_1234&PID_5678&MI_00\\6&LOCATION&0&0000"),
            usb("SERIAL", CONTAINER_A, true),
            usb_host(),
        ]);
        let second = classify_nodes(&[
            node("USBSTOR\\DISK&VEN_READER\\A&1"),
            node("USB\\VID_1234&PID_5678&MI_01\\6&LOCATION&0&0001"),
            usb("SERIAL", CONTAINER_A, true),
            usb_host(),
        ]);
        assert_eq!(first.kind, PnpEntityKind::UsbEnclosure);
        assert_eq!(first.identity_scope, PnpIdentityScope::HardwareUnique);
        assert_eq!(first.physical_device_ids, second.physical_device_ids);
        assert_eq!(first.physical_device_ids.len(), 2);
        assert_eq!(related_disks(2, &[(1, first), (2, second)]), vec![1, 2]);
    }

    #[test]
    fn independent_unique_usb_devices_have_disjoint_aliases() {
        let first = classify_nodes(&[usb("SERIAL_A", CONTAINER_A, true), usb_host()]);
        let second = classify_nodes(&[usb("SERIAL_B", CONTAINER_B, true), usb_host()]);
        assert!(!first
            .physical_device_ids
            .iter()
            .any(|id| second.physical_device_ids.contains(id)));
        assert_eq!(related_disks(1, &[(1, first), (2, second)]), vec![1]);
    }

    #[test]
    fn serial_alias_survives_changed_container_and_container_merges_other_interfaces() {
        let first = classify_nodes(&[usb("SERIAL", CONTAINER_A, true), usb_host()]);
        let second = classify_nodes(&[usb("SERIAL", CONTAINER_B, true), usb_host()]);
        let third = classify_nodes(&[usb("LOCATION_ONLY", CONTAINER_B, false), usb_host()]);
        assert_eq!(
            related_disks(3, &[(1, first), (2, second), (3, third)]),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn no_serial_usb_uses_live_container_never_port_as_key() {
        let identity = classify_nodes(&[usb("6&123456&0&2", CONTAINER_A, false), usb_host()]);
        assert_eq!(identity.identity_scope, PnpIdentityScope::LiveConnection);
        assert_eq!(
            identity.physical_device_ids,
            vec![format!("windows-pnp-container:{CONTAINER_A}")]
        );
        assert!(identity
            .issues
            .iter()
            .any(|issue| issue.contains("live connection")));
        assert_eq!(
            classify_nodes(&[usb("6&123456&0&2", SYSTEM_CONTAINER, false), usb_host()]).kind,
            PnpEntityKind::Unknown
        );
    }

    #[test]
    fn usbstor_or_interface_only_cannot_be_a_physical_entity() {
        assert_eq!(
            classify_nodes(&[node("USBSTOR\\DISK&VEN_READER\\SOMESERIAL&0"), usb_host()]).kind,
            PnpEntityKind::Unknown
        );
        assert_eq!(
            classify_nodes(&[node("USB\\VID_1234&PID_5678&MI_00\\SERIAL"), usb_host()]).kind,
            PnpEntityKind::Unknown
        );
    }

    #[test]
    fn hub_cannot_replace_missing_enclosure() {
        let mut hub = usb("HUB", CONTAINER_A, true);
        hub.service = Some("USBHUB3".into());
        assert_eq!(
            classify_nodes(&[node("USBSTOR\\DISK\\SERIAL"), hub, usb_host()]).kind,
            PnpEntityKind::Unknown
        );
    }

    #[test]
    fn native_sd_requires_memory_class_and_bus_unique_card_instance() {
        let identity = classify_nodes(&[node("SCSI\\DISK\\0"), sd("CARD_SERIAL", true), sd_host()]);
        assert_eq!(identity.kind, PnpEntityKind::NativeSdCard);
        assert!(identity.physical_device_ids[0].starts_with("windows-sd-card-unique:"));
        assert_eq!(
            classify_nodes(&[sd("SLOT", false), sd_host()]).kind,
            PnpEntityKind::Unknown
        );
        let mut sdio = node("SD\\VID_1234&PID_5678\\FUNCTION");
        sdio.capabilities = Some(CM_DEVCAP_UNIQUEID);
        sdio.compatible_ids = vec!["SD\\CLASS_01".into()];
        assert_eq!(
            classify_nodes(&[sdio, sd_host()]).kind,
            PnpEntityKind::Unknown
        );
    }

    #[test]
    fn usb_sd_reader_is_the_conservative_entity_not_inserted_card() {
        let identity = classify_nodes(&[
            sd("CARD_SERIAL", true),
            usb("READER", CONTAINER_A, true),
            usb_host(),
        ]);
        assert_eq!(identity.kind, PnpEntityKind::UsbEnclosure);
        assert!(!identity
            .physical_device_ids
            .iter()
            .any(|id| id.starts_with("windows-sd-card-unique:")));
    }

    #[test]
    fn sd_and_usb_can_share_container_alias_across_transports() {
        let mut card = sd("CARD_SERIAL", true);
        card.container_id = Some(CONTAINER_A.into());
        let native = classify_nodes(&[card, sd_host()]);
        let usb = classify_nodes(&[usb("READER", CONTAINER_A, true), usb_host()]);
        assert_eq!(related_disks(1, &[(1, native), (2, usb)]), vec![1, 2]);
    }

    #[test]
    fn pci_nvme_requires_real_class_and_supplies_no_physical_key_alone() {
        let identity = classify_nodes(&[node("SCSI\\DISK&VEN_NVME\\NAMESPACE_1"), nvme()]);
        assert!(identity.native_pci);
        assert_eq!(identity.kind, PnpEntityKind::PciController);
        assert!(identity.physical_device_ids.is_empty());
        let mut sata = nvme();
        sata.compatible_ids = vec!["PCI\\CC_010601".into()];
        assert!(!classify_nodes(&[sata]).native_pci);
    }

    #[test]
    fn nvme_namespaces_share_same_pci_entity_for_related_inventory() {
        let a = classify_nodes(&[node("SCSI\\DISK\\NAMESPACE_A"), nvme()]);
        let b = classify_nodes(&[node("SCSI\\DISK\\NAMESPACE_B"), nvme()]);
        assert_eq!(related_disks(3, &[(2, a), (3, b)]), vec![2, 3]);
    }

    #[test]
    fn rejected_usb_lun_still_limits_whole_device_scope() {
        let good = vec![
            node("USBSTOR\\DISK\\LUN0"),
            usb("READER", CONTAINER_A, true),
            usb_host(),
        ];
        let mut bad = good.clone();
        bad[0].instance_id = "USBSTOR\\DISK\\LUN1".into();
        bad[0].description = Some("VIRTUAL RAID LUN".into());
        let rejected = classify_nodes(&bad);
        assert_eq!(rejected.kind, PnpEntityKind::Unknown);
        assert!(rejected.physical_device_ids.is_empty());
        let related = related_disks(
            1,
            &[
                (2, inventory_identity(&bad)),
                (1, inventory_identity(&good)),
            ],
        );
        assert_eq!(related, vec![1, 2]);
        // The outer geometry check receives both non-empty LUNs and cannot
        // incorrectly conclude that only the requested source holds media.
        let nonempty: Vec<_> = related
            .into_iter()
            .filter(|disk| matches!(disk, 1 | 2))
            .collect();
        assert_ne!(nonempty, vec![1]);
    }

    #[test]
    fn rejected_nvme_namespace_still_limits_controller_scope() {
        let good = vec![node("SCSI\\DISK\\NS1"), nvme()];
        let mut bad = good.clone();
        bad[0].instance_id = "SCSI\\DISK\\NS2".into();
        bad[0].description = Some("VIRTUAL NAMESPACE".into());
        assert_eq!(classify_nodes(&bad).kind, PnpEntityKind::Unknown);
        assert_eq!(
            related_disks(
                1,
                &[
                    (2, inventory_identity(&bad)),
                    (1, inventory_identity(&good))
                ]
            ),
            vec![1, 2]
        );
    }

    #[test]
    fn virtual_cloud_remote_and_raid_evidence_reject_even_real_looking_pci() {
        for id in [
            "VMBUS\\INSTANCE",
            "ROOT\\VHDMP\\0000",
            "PCI\\VEN_1D0F&DEV_0061\\0000",
        ] {
            assert!(!classify_nodes(&[node(id), nvme()]).native_pci);
        }
        for text in [
            "VMWARE NVME",
            "AMAZON ELASTIC BLOCK STORE",
            "QEMU HARDDISK",
            "NVME-OF DISK",
            "EXAMPLE RAID DEVICE",
        ] {
            let mut disk = node("SCSI\\DISK\\0");
            disk.description = Some(text.into());
            assert!(!classify_nodes(&[disk, nvme()]).native_pci);
        }
    }

    #[test]
    fn null_system_and_malformed_containers_are_not_entity_keys() {
        for invalid in [
            ZERO_CONTAINER,
            SYSTEM_CONTAINER,
            "garbage",
            "9ad83401-90d4-465b-a82c-63fe05514f1z",
        ] {
            assert!(usable_container(Some(invalid)).is_none());
        }
        assert_eq!(
            usable_container(Some(&CONTAINER_A.to_uppercase())),
            Some(CONTAINER_A.into())
        );
    }

    #[test]
    fn usb_requires_positive_local_host_and_rejects_redirectors_even_with_valid_ids() {
        let device = usb("REAL_LOOKING_SERIAL", CONTAINER_A, true);
        let synthetic = classify_nodes(&[device.clone(), node("ROOT\\UNKNOWN_SOFTWARE_BUS\\0000")]);
        assert_eq!(synthetic.kind, PnpEntityKind::Unknown);
        assert!(synthetic.issues[0].contains("no positively identified local PCI USB host"));
        for id in [
            "ROOT\\USBIP\\0000",
            "ROOT\\VHCI\\0000",
            "ROOT\\USBREDIR\\0000",
            "ROOT\\TCPUSB\\0000",
        ] {
            assert_eq!(
                classify_nodes(&[device.clone(), node(id), usb_host()]).kind,
                PnpEntityKind::Unknown
            );
        }
        let mut redirector = node("ROOT\\CUSTOM\\0000");
        redirector.service = Some("RDPDR".into());
        assert_eq!(
            classify_nodes(&[device, redirector, usb_host()]).kind,
            PnpEntityKind::Unknown
        );
    }

    #[test]
    fn acpi_only_sd_and_usb_hosts_are_explicitly_unsupported() {
        assert_eq!(
            classify_nodes(&[usb("SERIAL", CONTAINER_A, true), node("ACPI\\PNP0D10\\0")]).kind,
            PnpEntityKind::Unknown
        );
        assert_eq!(
            classify_nodes(&[sd("CARD_SERIAL", true), node("ACPI\\PNP0D40\\0")]).kind,
            PnpEntityKind::Unknown
        );
        assert_eq!(
            classify_nodes(&[sd("CARD_SERIAL", true), usb_host()]).kind,
            PnpEntityKind::Unknown
        );
    }

    #[test]
    #[ignore = "explicit read-only live hardware diagnostic; prints device identifiers"]
    fn probe_live_disk_pnp() {
        let snapshot = enumerate_disks().expect("enumerate disk interfaces");
        for disk in &snapshot.disks {
            eprintln!(
                "disk {}: {:#?}",
                disk.evidence.disk_number,
                inspect_disk_pnp(disk.evidence.disk_number)
            );
        }
        for issue in &snapshot.issues {
            eprintln!("inventory issue: {issue}");
        }
        assert!(
            !snapshot.disks.is_empty(),
            "no disk ancestry could be queried"
        );
    }
}
