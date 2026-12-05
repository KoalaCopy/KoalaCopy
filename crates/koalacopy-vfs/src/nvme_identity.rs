//! Read-only NVMe controller identity, conditional on independently proven local
//! PCI ancestry. This module cannot establish that ancestry from Identify data.
//! See docs/nvme-identity.md for the supported profile and primary sources.

use std::fs::File;

const PROTOCOL_HEADER_OFFSET: usize = 8;
const PROTOCOL_HEADER_LENGTH: usize = 40;
const DESCRIPTOR_LENGTH: usize = 48;
const IDENTIFY_LENGTH: usize = 4096;
const RESPONSE_LENGTH: usize = DESCRIPTOR_LENGTH + IDENTIFY_LENGTH;

/// All keys identify aliases of ONE NVM subsystem, never separate replicas.
/// A caller must merge intersecting key sets transitively across all disks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NvmeIdentityEvidence {
    pub grouping_keys: Vec<String>,
    pub vendor_id: u16,
    pub subsystem_vendor_id: u16,
    pub serial: String,
    pub model: String,
    pub subsystem_nqn: Option<String>,
    pub fru_guid: Option<String>,
    pub version: u32,
    pub namespace_count: u32,
    pub multi_port: bool,
    pub multi_controller: bool,
    /// Necessary, not sufficient: the caller must also check volume extents,
    /// partitions and the complete sibling-disk inventory for this subsystem.
    pub whole_subsystem_scope_possible: bool,
}

pub(crate) fn inspect_nvme_evidence(
    file: &File,
    descriptor_text: &str,
) -> Result<NvmeIdentityEvidence, String> {
    #[cfg(windows)]
    {
        let response = query_controller(file)?;
        parse_response(&response, descriptor_text)
    }
    #[cfg(not(windows))]
    {
        let _ = (file, descriptor_text);
        Err("NVMe physical identity query is implemented only on Windows".into())
    }
}

#[cfg(windows)]
fn query_controller(file: &File) -> Result<Vec<u8>, String> {
    use std::mem::{offset_of, size_of};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::{
        NVMeDataTypeIdentify, PropertyStandardQuery, ProtocolTypeNvme,
        StorageAdapterProtocolSpecificProperty, IOCTL_STORAGE_QUERY_PROPERTY,
        STORAGE_PROPERTY_QUERY, STORAGE_PROTOCOL_DATA_DESCRIPTOR, STORAGE_PROTOCOL_SPECIFIC_DATA,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    // Byte encoding avoids unaligned typed casts, and these assertions prevent
    // silently using a different SDK ABI. The layout contains only DWORDs.
    if size_of::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>() != DESCRIPTOR_LENGTH
        || size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>() != PROTOCOL_HEADER_LENGTH
        || offset_of!(STORAGE_PROPERTY_QUERY, AdditionalParameters) != PROTOCOL_HEADER_OFFSET
        || offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, ProtocolSpecificData)
            != PROTOCOL_HEADER_OFFSET
    {
        return Err("unsupported Windows NVMe protocol structure layout".into());
    }
    let mut buffer = vec![0u8; RESPONSE_LENGTH];
    for (index, value) in [
        StorageAdapterProtocolSpecificProperty as u32,
        PropertyStandardQuery as u32,
        ProtocolTypeNvme as u32,
        NVMeDataTypeIdentify as u32,
        1, // NVME_IDENTIFY_CNS_CONTROLLER; deliberately not Identify Namespace.
        0, // No namespace/controller selection.
        PROTOCOL_HEADER_LENGTH as u32,
        IDENTIFY_LENGTH as u32,
        0,
        0,
        0,
        0,
    ]
    .into_iter()
    .enumerate()
    {
        buffer[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut returned = 0u32;
    // Only IOCTL_STORAGE_QUERY_PROPERTY is issued. No protocol pass-through,
    // firmware, format, namespace management or write command is used.
    let success = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if success == 0 {
        return Err(format!(
            "NVMe Identify Controller query failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if returned as usize > buffer.len() {
        return Err("NVMe query reported more bytes than the supplied buffer".into());
    }
    buffer.truncate(returned as usize);
    Ok(buffer)
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let value = bytes
        .get(offset..offset + 2)
        .ok_or("truncated NVMe identity")?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or("truncated NVMe protocol response")?;
    Ok(u32::from_le_bytes(
        value.try_into().map_err(|_| "invalid DWORD")?,
    ))
}

fn parse_response(response: &[u8], descriptor_text: &str) -> Result<NvmeIdentityEvidence, String> {
    if response.len() < DESCRIPTOR_LENGTH {
        return Err("truncated NVMe protocol descriptor".into());
    }
    // Microsoft's official Identify example checks Version == Size == 48.
    // Size here is the protocol descriptor header, not the 4096-byte payload.
    if u32_at(response, 0)? != DESCRIPTOR_LENGTH as u32
        || u32_at(response, 4)? != DESCRIPTOR_LENGTH as u32
    {
        return Err("unsupported NVMe protocol descriptor version/size".into());
    }
    if u32_at(response, 8)? != 3 || u32_at(response, 12)? != 1 {
        return Err("query did not return NVMe Identify protocol data".into());
    }
    if u32_at(response, 16)? != 1 || u32_at(response, 20)? != 0 {
        return Err("query did not return the requested controller Identify selection".into());
    }
    if [32, 36, 40, 44]
        .iter()
        .any(|offset| u32_at(response, *offset) != Ok(0))
    {
        return Err("unexpected NVMe Identify completion or selection fields".into());
    }
    let offset = u32_at(response, 24)? as usize;
    let length = u32_at(response, 28)? as usize;
    if offset < PROTOCOL_HEADER_LENGTH || offset % 4 != 0 || length != IDENTIFY_LENGTH {
        return Err("invalid NVMe Identify payload offset/length".into());
    }
    let start = PROTOCOL_HEADER_OFFSET
        .checked_add(offset)
        .ok_or("NVMe offset overflow")?;
    let end = start.checked_add(length).ok_or("NVMe length overflow")?;
    let identify = response
        .get(start..end)
        .ok_or("truncated 4096-byte NVMe Identify payload")?;
    parse_controller(identify, descriptor_text)
}

fn placeholder(value: &str) -> bool {
    let compact = value
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_uppercase())
        .collect::<Vec<_>>();
    if compact.len() < 4 || compact.iter().all(|byte| *byte == compact[0]) {
        return true;
    }
    let compact = String::from_utf8(compact).unwrap_or_default();
    matches!(
        compact.as_str(),
        "UNKNOWN"
            | "NONE"
            | "NULL"
            | "NA"
            | "DEFAULT"
            | "NOTSPECIFIED"
            | "NOTAVAILABLE"
            | "TOBEFILLEDBYOEM"
            | "SERIAL"
            | "SERIALNUMBER"
            | "NVME"
            | "NVMESSD"
            | "GENERIC"
            | "GENERICSSD"
            | "12345678"
            | "123456789"
            | "1234567890"
            | "0123456789"
            | "0123456789ABCDEF"
            | "123456789ABCDEF"
            | "DEADBEEF"
    )
}

fn identity_text(bytes: &[u8], name: &str) -> Result<String, String> {
    // NVMe SN/MN fields are ASCII and space-padded, not ATA byte-swapped or
    // arbitrary NUL-terminated strings. Embedded NUL/control/non-ASCII fails.
    if bytes
        .iter()
        .any(|byte| !byte.is_ascii_graphic() && *byte != b' ')
    {
        return Err(format!("invalid NVMe {name} encoding/padding"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "invalid NVMe ASCII identity")?
        .trim();
    if placeholder(text) {
        return Err(format!("empty or placeholder NVMe {name}"));
    }
    Ok(text.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn conservative_serial_key(value: &str) -> String {
    // This is an additional collision/alias key, not a rewriting of the NVMe
    // identity. It deliberately over-merges case/spacing changes, never splits.
    hex(&value
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .map(|byte| byte.to_ascii_uppercase())
        .collect::<Vec<_>>())
}

fn subsystem_nqn(bytes: &[u8]) -> Result<Option<String>, String> {
    if bytes.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .ok_or("NVMe SUBNQN is not NUL-terminated")?;
    if end > 223 || end == 0 || bytes[end..].iter().any(|byte| *byte != 0) {
        return Err("invalid NVMe SUBNQN length/trailing bytes".into());
    }
    let nqn = std::str::from_utf8(&bytes[..end]).map_err(|_| "NVMe SUBNQN is not UTF-8")?;
    // Unicode NQNs exist, but this initial physical-identity profile does not
    // normalize or reinterpret them. Refuse instead of inventing an alias.
    if !nqn
        .bytes()
        .all(|byte| byte.is_ascii_graphic() || byte == b' ')
    {
        return Err("non-ASCII or control-character NVMe SUBNQN is not supported".into());
    }
    let (authority, unique) = nqn
        .split_once(':')
        .ok_or("NVMe SUBNQN lacks unique suffix")?;
    let prefix = authority
        .strip_prefix("nqn.")
        .ok_or("invalid NVMe SUBNQN prefix")?;
    let (date, domain) = prefix
        .split_once('.')
        .ok_or("invalid NVMe SUBNQN authority")?;
    let date_bytes = date.as_bytes();
    if date_bytes.len() != 7
        || date_bytes[4] != b'-'
        || !date_bytes[..4].iter().all(u8::is_ascii_digit)
        || !date_bytes[5..].iter().all(u8::is_ascii_digit)
        || date[..4].parse::<u32>().unwrap_or(0) < 1970
        || !(1..=12).contains(&date[5..].parse::<u8>().unwrap_or(0))
    {
        return Err("invalid NVMe SUBNQN authority date".into());
    }
    if domain.split('.').count() < 2
        || domain.split('.').any(|label| {
            label.is_empty()
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err("invalid NVMe SUBNQN reverse-domain authority".into());
    }
    if placeholder(unique) {
        return Err("empty or placeholder NVMe SUBNQN unique suffix".into());
    }
    if domain == "org.nvmexpress" {
        let uuid = unique
            .strip_prefix("uuid:")
            .ok_or("unsupported reserved NVMe SUBNQN authority")?;
        if date != "2014-08"
            || uuid.len() != 36
            || uuid.bytes().enumerate().any(|(index, byte)| {
                if [8, 13, 18, 23].contains(&index) {
                    byte != b'-'
                } else {
                    !byte.is_ascii_hexdigit()
                }
            })
            || uuid
                .bytes()
                .filter(|byte| *byte != b'-')
                .all(|byte| byte == b'0')
            || uuid
                .bytes()
                .filter(|byte| *byte != b'-')
                .all(|byte| byte.eq_ignore_ascii_case(&b'f'))
        {
            return Err("invalid/placeholder UUID-form NVMe SUBNQN".into());
        }
    }
    // NQNs are compared as binary strings; never fold case or normalize Unicode.
    Ok(Some(nqn.to_string()))
}

fn parse_controller(data: &[u8], descriptor_text: &str) -> Result<NvmeIdentityEvidence, String> {
    if data.len() != IDENTIFY_LENGTH {
        return Err("NVMe controller Identify must contain exactly 4096 bytes".into());
    }
    let vendor_id = u16_at(data, 0)?;
    let subsystem_vendor_id = u16_at(data, 2)?;
    if matches!(vendor_id, 0 | 0xffff) || matches!(subsystem_vendor_id, 0 | 0xffff) {
        return Err("invalid NVMe vendor/subsystem vendor identifier".into());
    }
    // These known emulated/cloud PCI vendors cannot establish local media.
    if matches!(
        vendor_id,
        0x1414 | 0x15ad | 0x1af4 | 0x1b36 | 0x80ee | 0x1d0f | 0x1ae0
    ) {
        return Err(
            "virtual/cloud NVMe controller vendor cannot prove physical independence".into(),
        );
    }
    let serial = identity_text(&data[4..24], "serial number")?;
    let model = identity_text(&data[24..64], "model number")?;
    let version = u32_at(data, 80)?;
    // VER was reserved in early controllers. 0 is accepted only as a legacy
    // unknown revision; future major layouts require a reviewed parser.
    if version != 0 && !matches!(version >> 16, 1 | 2) {
        return Err("unsupported NVMe Identify revision".into());
    }
    let cmic = data[76];
    if cmic & 0x04 != 0 {
        return Err("NVMe controller is an SR-IOV virtual function".into());
    }
    if cmic & 0xf0 != 0 {
        return Err("unknown NVMe multi-controller capability bits".into());
    }
    if u16_at(data, 256)? & 0x80 != 0 {
        return Err("NVMe virtualization-management topology is not supported".into());
    }
    if !matches!(data[111], 0 | 1) || (version >= 0x0001_0400 && data[111] == 0) {
        return Err(
            "NVMe administrative/discovery controller is not a local media identity".into(),
        );
    }
    if data[1792..2048].iter().any(|byte| *byte != 0) {
        return Err("NVMe over Fabrics controller data cannot prove local physical media".into());
    }
    let namespace_count = u32_at(data, 516)?;
    if namespace_count == 0 || namespace_count == u32::MAX {
        return Err("NVMe controller has invalid namespace capacity".into());
    }
    let nqn = subsystem_nqn(&data[768..1024])?;
    if version >= 0x0001_0201 && nqn.is_none() {
        return Err("NVMe 1.2.1 or newer controller is missing mandatory SUBNQN".into());
    }
    let fru = &data[112..128];
    let fru_guid = if fru.iter().all(|byte| *byte == 0) {
        None
    } else {
        if fru.iter().all(|byte| *byte == 0xff)
            || fru[8..11].iter().all(|byte| *byte == 0)
            || fru[8..11].iter().all(|byte| *byte == 0xff)
        {
            return Err("invalid/placeholder NVMe FRU global identifier".into());
        }
        Some(hex(fru))
    };
    let combined =
        format!("{descriptor_text} {model} {}", nqn.as_deref().unwrap_or("")).to_ascii_lowercase();
    if [
        "virtual",
        "vmware",
        "vbox",
        "qemu",
        "bochs",
        "xen",
        "hyper-v",
        "hyperv",
        "parallels",
        "raid",
        "storage space",
        "microsoft",
        "msft",
        "amazon",
        "elastic block",
        "google",
        "nvme-of",
        "nvmeof",
        "fabrics",
        "tcp",
        "rdma",
        "iscsi",
        "remote",
        "netapp",
        "powerflex",
        "pure storage",
        "lightbits",
        "storage array",
    ]
    .iter()
    .any(|marker| combined.contains(marker))
    {
        return Err("virtual, remote, or aggregated NVMe storage identity is not supported".into());
    }
    let multi_port = cmic & 1 != 0;
    let multi_controller = cmic & 2 != 0;
    if (multi_port || multi_controller || cmic & 8 != 0) && nqn.is_none() {
        return Err("multi-port/controller NVMe lacks a shared subsystem NQN".into());
    }
    let mut grouping_keys = vec![
        format!(
            "windows-nvme-subsystem-v1:{vendor_id:04x}:{}:{}",
            hex(serial.as_bytes()),
            hex(model.as_bytes())
        ),
        format!(
            "windows-nvme-serial-alias-v1:{vendor_id:04x}:{}",
            conservative_serial_key(&serial)
        ),
    ];
    if let Some(nqn) = &nqn {
        grouping_keys.push(format!("windows-nvme-subnqn-v1:{}", hex(nqn.as_bytes())));
    }
    if let Some(fru_guid) = &fru_guid {
        grouping_keys.push(format!("windows-nvme-fru-v1:{fru_guid}"));
    }
    grouping_keys.sort();
    grouping_keys.dedup();
    Ok(NvmeIdentityEvidence {
        grouping_keys,
        vendor_id,
        subsystem_vendor_id,
        serial,
        model,
        subsystem_nqn: nqn,
        fru_guid,
        version,
        namespace_count,
        multi_port,
        multi_controller,
        whole_subsystem_scope_possible: namespace_count == 1 && cmic & 0x0b == 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn text_field(bytes: &mut [u8], offset: usize, length: usize, value: &str) {
        bytes[offset..offset + length].fill(b' ');
        bytes[offset..offset + value.len()].copy_from_slice(value.as_bytes());
    }
    fn nqn_field(data: &mut [u8], value: &str) {
        data[768..1024].fill(0);
        data[768..768 + value.len()].copy_from_slice(value.as_bytes());
    }
    fn controller() -> Vec<u8> {
        let mut data = vec![0u8; IDENTIFY_LENGTH];
        data[..2].copy_from_slice(&0x1234u16.to_le_bytes());
        data[2..4].copy_from_slice(&0x5678u16.to_le_bytes());
        text_field(&mut data, 4, 20, "KOALACOPY20261205A001");
        text_field(&mut data, 24, 40, "TEST NVMe DEVICE");
        text_field(&mut data, 64, 8, "FW123456");
        put_u32(&mut data, 80, 0x0001_0400);
        data[111] = 1;
        put_u32(&mut data, 516, 1);
        nqn_field(&mut data, "nqn.2026-12.com.koalacopy:controller-test-A001");
        data
    }
    fn response(data: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; RESPONSE_LENGTH];
        for (i, value) in [48, 48, 3, 1, 1, 0, 40, 4096, 0, 0, 0, 0]
            .into_iter()
            .enumerate()
        {
            put_u32(&mut bytes, i * 4, value);
        }
        bytes[48..].copy_from_slice(data);
        bytes
    }
    fn shared(a: &NvmeIdentityEvidence, b: &NvmeIdentityEvidence) -> bool {
        a.grouping_keys
            .iter()
            .any(|key| b.grouping_keys.contains(key))
    }

    #[test]
    fn valid_controller_response_produces_subsystem_aliases() {
        let evidence = parse_response(&response(&controller()), "TEST NVMe DEVICE").unwrap();
        assert_eq!(evidence.vendor_id, 0x1234);
        assert_eq!(evidence.grouping_keys.len(), 3);
        assert_eq!(evidence.namespace_count, 1);
        assert!(evidence.whole_subsystem_scope_possible);
        assert!(!evidence
            .grouping_keys
            .iter()
            .any(|key| key.contains("PhysicalDrive")));
    }
    #[test]
    fn namespace_count_controller_id_and_firmware_never_split_a_device() {
        let first = parse_controller(&controller(), "").unwrap();
        let mut second = controller();
        second[78..80].copy_from_slice(&87u16.to_le_bytes());
        put_u32(&mut second, 516, 32);
        text_field(&mut second, 64, 8, "OTHERFW");
        let second = parse_controller(&second, "").unwrap();
        assert_eq!(first.grouping_keys, second.grouping_keys);
        assert!(!second.whole_subsystem_scope_possible);
    }
    #[test]
    fn shared_nqn_merges_different_controllers_conservatively() {
        let first = parse_controller(&controller(), "").unwrap();
        let mut second = controller();
        second[76] = 3;
        text_field(&mut second, 4, 20, "DIFFERENT20261205B02");
        text_field(&mut second, 24, 40, "DIFFERENT CONTROLLER MODEL");
        let second = parse_controller(&second, "").unwrap();
        assert!(shared(&first, &second));
        assert!(!second.whole_subsystem_scope_possible);
    }
    #[test]
    fn serial_collision_alias_merges_model_case_and_spacing_variants() {
        let mut data = controller();
        text_field(&mut data, 4, 20, "SN-1234 Abcd");
        let first = parse_controller(&data, "").unwrap();
        text_field(&mut data, 4, 20, "sn-1234abcd");
        text_field(&mut data, 24, 40, "ALTERNATE MODEL NAME");
        nqn_field(&mut data, "nqn.2026-12.com.koalacopy:another-controller-B002");
        assert!(shared(&first, &parse_controller(&data, "").unwrap()));
    }
    #[test]
    fn shared_fru_merges_distinct_subsystem_names() {
        let mut a = controller();
        a[112..128].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 0x12, 0x34, 0x56, 9, 10, 11, 12, 13]);
        let mut b = a.clone();
        text_field(&mut b, 4, 20, "SECOND20261205B002");
        nqn_field(&mut b, "nqn.2026-12.com.koalacopy:second-subsystem-B002");
        assert!(shared(
            &parse_controller(&a, "").unwrap(),
            &parse_controller(&b, "").unwrap()
        ));
    }
    #[test]
    fn truly_different_supported_subsystems_have_no_shared_alias() {
        let first = parse_controller(&controller(), "").unwrap();
        let mut second = controller();
        text_field(&mut second, 4, 20, "SECOND20261205B002");
        nqn_field(&mut second, "nqn.2026-12.com.koalacopy:second-subsystem-B002");
        assert!(!shared(&first, &parse_controller(&second, "").unwrap()));
    }
    #[test]
    fn legacy_without_nqn_requires_single_controller_and_port() {
        let mut data = controller();
        data[768..1024].fill(0);
        put_u32(&mut data, 80, 0x0001_0200);
        data[111] = 0;
        assert_eq!(parse_controller(&data, "").unwrap().grouping_keys.len(), 2);
        for cmic in [1, 2, 3, 8] {
            data[76] = cmic;
            assert!(parse_controller(&data, "").is_err());
        }
        data[76] = 0;
        put_u32(&mut data, 80, 0x0001_0201);
        assert!(parse_controller(&data, "")
            .unwrap_err()
            .contains("mandatory SUBNQN"));
    }
    #[test]
    fn malformed_descriptor_headers_and_response_selections_are_rejected() {
        for (offset, value) in [
            (0, 0),
            (0, 49),
            (4, 4144),
            (8, 2),
            (12, 2),
            (16, 0),
            (20, 1),
            (32, 1),
            (36, 1),
            (40, 1),
            (44, 1),
        ] {
            let mut bytes = response(&controller());
            put_u32(&mut bytes, offset, value);
            assert!(parse_response(&bytes, "").is_err(), "offset={offset}");
        }
    }
    #[test]
    fn truncated_overlapping_unaligned_and_overflowing_payloads_are_rejected() {
        let bytes = response(&controller());
        for length in [0, 7, 47, 48, 512, 4143] {
            assert!(parse_response(&bytes[..length], "").is_err());
        }
        for (offset, length) in [
            (0, 4096),
            (36, 4096),
            (41, 4096),
            (u32::MAX, 4096),
            (40, 4095),
            (40, 4097),
            (40, u32::MAX),
        ] {
            let mut bytes = bytes.clone();
            put_u32(&mut bytes, 24, offset);
            put_u32(&mut bytes, 28, length);
            assert!(parse_response(&bytes, "").is_err());
        }
    }
    #[test]
    fn a_valid_nondefault_aligned_payload_offset_is_supported() {
        let mut bytes = response(&controller());
        bytes.splice(48..48, [0u8; 8]);
        put_u32(&mut bytes, 24, 48);
        assert!(parse_response(&bytes, "").is_ok());
    }
    #[test]
    fn vf_virtualization_remote_discovery_and_unknown_capabilities_fail_closed() {
        for (offset, value) in [
            (76, 4),
            (76, 0x10),
            (111, 2),
            (111, 3),
            (111, 0),
            (256, 0x80),
            (1792, 1),
        ] {
            let mut data = controller();
            data[offset] = value;
            assert!(parse_controller(&data, "").is_err(), "offset={offset}");
        }
        for marker in [
            "VMware",
            "QEMU",
            "Hyper-V",
            "NVMe-oF",
            "NVMe TCP",
            "Storage Spaces",
            "RAID",
            "Amazon Elastic Block",
            "Remote NVMe",
        ] {
            assert!(parse_controller(&controller(), marker).is_err(), "{marker}");
        }
        for vendor in [
            0u16, 0xffff, 0x1414, 0x15ad, 0x1af4, 0x1b36, 0x80ee, 0x1d0f, 0x1ae0,
        ] {
            let mut data = controller();
            data[..2].copy_from_slice(&vendor.to_le_bytes());
            assert!(parse_controller(&data, "").is_err());
        }
    }
    #[test]
    fn identity_placeholders_invalid_padding_and_invalid_namespaces_fail_closed() {
        for value in [
            "",
            "0000000000000",
            "FFFFFFFFFFFF",
            "unknown",
            "1234567890",
            "To Be Filled By OEM",
            "Serial Number",
        ] {
            let mut data = controller();
            text_field(&mut data, 4, 20, value);
            assert!(parse_controller(&data, "").is_err(), "{value}");
        }
        for bad in [0u8, 1, 0x7f, 0xff] {
            let mut data = controller();
            data[12] = bad;
            assert!(parse_controller(&data, "").is_err());
        }
        for namespaces in [0, u32::MAX] {
            let mut data = controller();
            put_u32(&mut data, 516, namespaces);
            assert!(parse_controller(&data, "").is_err());
        }
        for length in [0, 512, 4095, 4097] {
            assert!(parse_controller(&vec![0; length], "").is_err());
        }
    }
    #[test]
    fn nqn_format_termination_and_placeholder_rejections_are_explicit() {
        for value in [
            "not-an-nqn",
            "nqn.2026-13.com.test:valid-suffix",
            "nqn.2026-12.invalid:valid-suffix",
            "nqn.2026-12.com.test:unknown",
            "nqn.2026-12.com.test:",
            "nqn.2026-12.com.test:has\ttab",
            "nqn.2014-08.org.nvmexpress:not-a-uuid",
            "nqn.2014-08.org.nvmexpress:uuid:00000000-0000-0000-0000-000000000000",
        ] {
            let mut data = controller();
            nqn_field(&mut data, value);
            assert!(parse_controller(&data, "").is_err(), "{value}");
        }
        let mut data = controller();
        data[768..1024].fill(b'x');
        assert!(parse_controller(&data, "").is_err());
        let mut data = controller();
        data[1023] = 1;
        assert!(parse_controller(&data, "").is_err());
        let mut data = controller();
        nqn_field(
            &mut data,
            "nqn.2014-08.org.nvmexpress:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
        );
        assert!(parse_controller(&data, "").is_ok());
    }
    #[test]
    fn nqn_bytes_are_preserved_without_case_folding() {
        let mut data = controller();
        let nqn = "nqn.2026-12.com.koalacopy:CaseSensitive-A001";
        nqn_field(&mut data, nqn);
        let evidence = parse_controller(&data, "").unwrap();
        assert_eq!(evidence.subsystem_nqn.as_deref(), Some(nqn));
        assert!(evidence
            .grouping_keys
            .contains(&format!("windows-nvme-subnqn-v1:{}", hex(nqn.as_bytes()))));
    }
    #[test]
    fn legal_nqn_suffix_spaces_are_preserved_as_raw_identity_bytes() {
        let mut data = controller();
        let nqn = "nqn.2019-10.com.kioxia:TEST MODEL NAME SN1234";
        nqn_field(&mut data, nqn);
        let evidence = parse_controller(&data, "").unwrap();
        assert_eq!(evidence.subsystem_nqn.as_deref(), Some(nqn));
        assert!(evidence
            .grouping_keys
            .contains(&format!("windows-nvme-subnqn-v1:{}", hex(nqn.as_bytes()))));
        nqn_field(&mut data, "nqn.2019-10.com.kio xia:TEST MODEL NAME SN1234");
        assert!(parse_controller(&data, "").is_err());
    }
    #[test]
    fn hostile_arbitrary_buffers_never_panic_or_gain_identity() {
        for seed in 0..128u32 {
            let mut value = seed;
            let length = (seed as usize * 83) % 5000;
            let bytes = (0..length)
                .map(|_| {
                    value = value.wrapping_mul(1664525).wrapping_add(1013904223);
                    (value >> 24) as u8
                })
                .collect::<Vec<_>>();
            assert!(parse_response(&bytes, "").is_err());
        }
    }

    /// Explicit opt-in only. Opens a real device with desired access 0 and sends
    /// a read-only property query; prints no serial number or NQN.
    #[cfg(windows)]
    #[test]
    #[ignore = "requires explicit KOALACOPY_NVME_PROBE_DISK_NUMBER for read-only local hardware probe"]
    fn local_nvme_read_only_probe() {
        use std::os::windows::fs::OpenOptionsExt;
        let number = std::env::var("KOALACOPY_NVME_PROBE_DISK_NUMBER")
            .expect("set disk number explicitly")
            .parse::<u32>()
            .unwrap();
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(3)
            .open(format!(r"\\.\PhysicalDrive{number}"))
            .unwrap();
        let first = inspect_nvme_evidence(&file, "NVMe local read-only probe").unwrap();
        let second = inspect_nvme_evidence(&file, "NVMe local read-only probe").unwrap();
        assert_eq!(first, second);
        eprintln!("Read-only NVMe probe: model={}, version={:#x}, namespaces={}, alias_count={}, whole_subsystem_scope_possible={}",first.model,first.version,first.namespace_count,first.grouping_keys.len(),first.whole_subsystem_scope_possible);
    }
}
