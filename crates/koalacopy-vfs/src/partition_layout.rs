//! Read-only partition-table evidence, independent of mounted-volume discovery.

use serde::{Deserialize, Serialize};

pub const PARTITION_LAYOUT_METHOD: &str = "windows_ioctl_query_only";
const BASIC_MBR_TYPES: [u8; 7] = [0x01, 0x04, 0x06, 0x07, 0x0b, 0x0c, 0x0e];
const GPT_BASIC_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
const MAX_PARTITION_SLOTS: u32 = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartitionLayoutStatus {
    Confirmed,
    PermissionDenied,
    #[default]
    Unavailable,
    Unsupported,
    Changed,
    Invalid,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PartitionLayoutEntry {
    pub partition_number: u32,
    pub offset_bytes: u64,
    pub size_bytes: u64,
    pub kind: String,
    pub mbr_type: Option<u8>,
    pub gpt_type: Option<String>,
    pub gpt_partition_id: Option<String>,
    pub gpt_attributes: Option<u64>,
    pub hidden: bool,
    pub service: bool,
    pub boot: bool,
    pub rewrite_partition: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PartitionLayoutEvidence {
    pub status: PartitionLayoutStatus,
    pub method: String,
    pub partition_style: Option<String>,
    pub partition_count: u32,
    pub partition_slots: u32,
    pub complete: bool,
    pub single_data_partition: bool,
    pub checked_twice: bool,
    pub binding_verified: bool,
    pub matched_partition_number: Option<u32>,
    pub volume_offset_bytes: Option<u64>,
    pub volume_length_bytes: Option<u64>,
    pub disk_size_bytes: Option<u64>,
    pub layout_fingerprint: Option<String>,
    pub error_code: Option<i32>,
    pub reason: Option<String>,
    pub partitions: Vec<PartitionLayoutEntry>,
}

impl PartitionLayoutEvidence {
    pub fn has_confirmed_single_partition(&self) -> bool {
        if self.status != PartitionLayoutStatus::Confirmed
            || self.method != PARTITION_LAYOUT_METHOD
            || !self.complete
            || !self.single_data_partition
            || !self.checked_twice
            || !self.binding_verified
            || self.error_code.is_some()
            || self.reason.is_some()
            || self.partition_count != 1
            || self.partitions.len() != 1
            || self.partition_slots == 0
            || self.partition_slots > MAX_PARTITION_SLOTS
            || !self.layout_fingerprint.as_ref().is_some_and(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            })
        {
            return false;
        }
        let entry = &self.partitions[0];
        let valid_type = match self.partition_style.as_deref() {
            Some("mbr") => {
                self.partition_slots % 4 == 0
                    && entry
                        .mbr_type
                        .is_some_and(|kind| BASIC_MBR_TYPES.contains(&kind))
                    && entry.gpt_type.is_none()
                    && entry.gpt_partition_id.is_none()
                    && entry.gpt_attributes.is_none()
            }
            Some("gpt") => {
                entry.mbr_type.is_none()
                    && entry.gpt_type.as_deref() == Some(GPT_BASIC_DATA)
                    && entry
                        .gpt_partition_id
                        .as_deref()
                        .is_some_and(valid_nonzero_guid)
                    && entry.gpt_attributes == Some(0)
            }
            _ => false,
        };
        valid_type
            && entry.kind == "basic_data"
            && entry.partition_number > 0
            && !entry.hidden
            && !entry.service
            && !entry.boot
            && !entry.rewrite_partition
            && self.matched_partition_number == Some(entry.partition_number)
            && self.volume_offset_bytes == Some(entry.offset_bytes)
            && self.volume_length_bytes == Some(entry.size_bytes)
            && entry.offset_bytes > 0
            && entry.size_bytes > 0
            && entry.offset_bytes % 512 == 0
            && entry.size_bytes % 512 == 0
            && entry
                .offset_bytes
                .checked_add(entry.size_bytes)
                .zip(self.disk_size_bytes)
                .is_some_and(|(end, size)| end <= size)
    }
}

fn valid_nonzero_guid(value: &str) -> bool {
    value.len() == 36
        && value != "00000000-0000-0000-0000-000000000000"
        && value.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

#[cfg(windows)]
mod native {
    use super::*;
    use koalacopy_hash::{hash_bytes, HashAlgorithm};
    use std::collections::HashSet;
    use std::fs::File;
    use std::io;
    use std::mem::{offset_of, size_of};
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Ioctl::*;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const MAX_PARTITIONS: u32 = MAX_PARTITION_SLOTS;
    const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;
    const LAYOUT_HEADER: usize = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
    const ENTRY_SIZE: usize = size_of::<PARTITION_INFORMATION_EX>();
    const ENTRY_UNION: usize = offset_of!(PARTITION_INFORMATION_EX, Anonymous);

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RawSnapshot {
        disk_number: u32,
        disk_size: u64,
        sector_size: u32,
        layout: Vec<u8>,
    }

    #[derive(Clone, Debug)]
    struct QueryFailure {
        status: PartitionLayoutStatus,
        code: Option<i32>,
        reason: String,
    }

    impl QueryFailure {
        fn invalid(reason: impl Into<String>) -> Self {
            Self {
                status: PartitionLayoutStatus::Invalid,
                code: None,
                reason: reason.into(),
            }
        }
        fn changed(reason: impl Into<String>) -> Self {
            Self {
                status: PartitionLayoutStatus::Changed,
                code: None,
                reason: reason.into(),
            }
        }
        fn unsupported(reason: impl Into<String>) -> Self {
            Self {
                status: PartitionLayoutStatus::Unsupported,
                code: None,
                reason: reason.into(),
            }
        }
        fn io(operation: &str, error: io::Error) -> Self {
            let code = error.raw_os_error();
            let status = match code {
                Some(5 | 1314) => PartitionLayoutStatus::PermissionDenied,
                Some(1 | 50 | 87) => PartitionLayoutStatus::Unsupported,
                _ if error.kind() == io::ErrorKind::PermissionDenied => {
                    PartitionLayoutStatus::PermissionDenied
                }
                _ => PartitionLayoutStatus::Unavailable,
            };
            Self {
                status,
                code,
                reason: format!("{operation}: {error}"),
            }
        }
    }

    pub(crate) struct PartitionLayoutBinding {
        pub expected_disk_number: u32,
        pub volume_offset: i64,
        pub volume_length: i64,
        pub volume_partition: Option<VolumePartitionSnapshot>,
        pub bindings_unchanged: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct VolumePartitionSnapshot {
        pub partition_number: u32,
        pub partition_style: u32,
        pub offset: i64,
        pub length: i64,
        raw: Vec<u8>,
    }

    pub(crate) struct PartitionLayoutSnapshot(Result<RawSnapshot, QueryFailure>);

    pub(crate) fn query_partition_layout_snapshot(disk: &File) -> PartitionLayoutSnapshot {
        PartitionLayoutSnapshot((|| {
            let number = query_disk_number(disk)?;
            let (disk_size, sector_size) = query_geometry(disk)?;
            let layout = query(disk, IOCTL_DISK_GET_DRIVE_LAYOUT_EX).map_err(|error| {
                QueryFailure::io("query-only IOCTL_DISK_GET_DRIVE_LAYOUT_EX", error)
            })?;
            if number != query_disk_number(disk)?
                || (disk_size, sector_size) != query_geometry(disk)?
            {
                return Err(QueryFailure::changed(
                    "disk number or geometry changed while reading the partition table",
                ));
            }
            Ok(RawSnapshot {
                disk_number: number,
                disk_size,
                sector_size,
                layout,
            })
        })())
    }

    pub(crate) fn query_volume_partition_snapshot(
        volume: &File,
    ) -> io::Result<VolumePartitionSnapshot> {
        let bytes = query(volume, IOCTL_DISK_GET_PARTITION_INFO_EX)?;
        parse_volume_partition_snapshot(bytes)
    }

    fn parse_volume_partition_snapshot(bytes: Vec<u8>) -> io::Result<VolumePartitionSnapshot> {
        if bytes.len() < ENTRY_SIZE || !matches!(u32_at(&bytes, 0), Some(0 | 1)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "volume partition information is truncated or unsupported",
            ));
        }
        let number = u32_at(
            &bytes,
            offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
        )
        .unwrap();
        let offset = i64_at(&bytes, offset_of!(PARTITION_INFORMATION_EX, StartingOffset)).unwrap();
        let size = i64_at(
            &bytes,
            offset_of!(PARTITION_INFORMATION_EX, PartitionLength),
        )
        .unwrap();
        if number == 0 || offset <= 0 || size <= 0 || offset.checked_add(size).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "volume has no valid numbered partition extent",
            ));
        }
        Ok(VolumePartitionSnapshot {
            partition_number: number,
            partition_style: u32_at(&bytes, 0).unwrap(),
            offset,
            length: size,
            raw: bytes,
        })
    }

    pub(crate) fn finalize_partition_layout(
        first: PartitionLayoutSnapshot,
        second: PartitionLayoutSnapshot,
        binding: PartitionLayoutBinding,
    ) -> PartitionLayoutEvidence {
        let mut evidence = PartitionLayoutEvidence {
            method: PARTITION_LAYOUT_METHOD.into(),
            volume_offset_bytes: u64::try_from(binding.volume_offset).ok(),
            volume_length_bytes: u64::try_from(binding.volume_length).ok(),
            ..Default::default()
        };
        let outcome = (|| {
            // Never report an earlier successful layout as current when outer
            // physical-identity/extent/volume-GUID binding checks detected change.
            if !binding.bindings_unchanged {
                return Err(QueryFailure::changed("disk identity, volume binding, or volume partition number changed between layout queries"));
            }
            let first = first.0?;
            let second = second.0?;
            evidence.disk_size_bytes = Some(second.disk_size);
            if first != second {
                return Err(QueryFailure::changed(
                    "disk partition layout or geometry changed between the two complete queries",
                ));
            }
            evidence.checked_twice = true;
            if second.disk_number != binding.expected_disk_number {
                return Err(QueryFailure::changed(
                    "the held disk handle does not match the volume's current disk number",
                ));
            }
            evidence.binding_verified = true;
            let parsed = parse_layout(&second.layout, second.disk_size, second.sector_size)?;
            evidence.partition_style = Some(parsed.style);
            evidence.partition_count = parsed.entries.len() as u32;
            evidence.partition_slots = parsed.slots;
            evidence.partitions = parsed.entries;
            evidence.complete = true;
            evidence.layout_fingerprint = Some(
                hash_bytes(&second.layout, &[HashAlgorithm::Sha256])
                    .map_err(|error| QueryFailure::invalid(error.to_string()))?
                    .get(&HashAlgorithm::Sha256)
                    .cloned()
                    .ok_or_else(|| QueryFailure::invalid("layout SHA-256 digest is absent"))?,
            );
            evidence.status = PartitionLayoutStatus::Confirmed;
            if binding.volume_offset <= 0 || binding.volume_length <= 0 {
                evidence.reason = Some("the volume has no positive exact partition extent".into());
                return Ok(());
            }
            let volume_entry = if let Some(volume) = &binding.volume_partition {
                if volume.offset != binding.volume_offset
                    || volume.length != binding.volume_length
                    || volume.partition_style != u32_at(&second.layout, 0).unwrap()
                {
                    return Err(QueryFailure::changed("volume partition information contradicts the current volume extent or disk partition style"));
                }
                // Parse the independent volume reply with the actual disk header
                // to compare every safety-relevant type/GUID/flag/extent field.
                let slots = if volume.partition_style == 0 { 4 } else { 1 };
                let mut volume_layout = vec![0u8; LAYOUT_HEADER + slots * ENTRY_SIZE];
                volume_layout[..LAYOUT_HEADER].copy_from_slice(&second.layout[..LAYOUT_HEADER]);
                volume_layout[4..8].copy_from_slice(&(slots as u32).to_le_bytes());
                volume_layout[LAYOUT_HEADER..LAYOUT_HEADER + ENTRY_SIZE]
                    .copy_from_slice(&volume.raw[..ENTRY_SIZE]);
                let mut entries =
                    parse_layout(&volume_layout, second.disk_size, second.sector_size)?.entries;
                if entries.len() != 1 {
                    return Err(QueryFailure::invalid("independent volume partition information did not yield one complete partition"));
                }
                Some(entries.remove(0))
            } else {
                None
            };
            if volume_entry
                .as_ref()
                .is_some_and(|entry| !evidence.partitions.contains(entry))
            {
                return Err(QueryFailure::changed("independent volume partition type, GUID, flags, number, or extent contradicts the complete disk layout"));
            }
            evidence.matched_partition_number = evidence
                .partitions
                .iter()
                .find(|entry| {
                    volume_entry.as_ref() == Some(*entry)
                        && entry.offset_bytes == binding.volume_offset as u64
                        && entry.size_bytes == binding.volume_length as u64
                })
                .map(|entry| entry.partition_number);
            // The public invariant helper checks type/flags/count/bounds as well
            // as matching the independently queried volume partition number.
            evidence.single_data_partition = true;
            if !evidence.has_confirmed_single_partition() {
                evidence.single_data_partition = false;
                evidence.reason = Some(if binding.volume_partition.is_none() {
                    "the volume's partition number could not be independently queried".into()
                } else if evidence.partition_count != 1 {
                    format!("the disk contains {} nonempty partitions; every EFI, reserved, recovery, hidden, and unknown partition is included", evidence.partition_count)
                } else if evidence.matched_partition_number.is_none() {
                    "the volume partition number, offset, and length do not exactly match the complete disk layout".into()
                } else {
                    "the sole partition is not an ordinary unflagged supported data partition"
                        .into()
                });
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            evidence.status = error.status;
            evidence.error_code = error.code;
            evidence.reason = Some(error.reason);
            evidence.complete = false;
            evidence.single_data_partition = false;
            if evidence.status == PartitionLayoutStatus::Changed {
                evidence.binding_verified = false;
            }
        }
        evidence
    }

    struct ParsedLayout {
        style: String,
        slots: u32,
        entries: Vec<PartitionLayoutEntry>,
    }

    fn parse_layout(
        bytes: &[u8],
        disk_size: u64,
        sector_size: u32,
    ) -> Result<ParsedLayout, QueryFailure> {
        if bytes.len() < LAYOUT_HEADER {
            return Err(QueryFailure::invalid("truncated partition layout header"));
        }
        if disk_size == 0
            || sector_size < 512
            || sector_size > 65536
            || !sector_size.is_power_of_two()
            || disk_size % u64::from(sector_size) != 0
        {
            return Err(QueryFailure::invalid(
                "disk geometry has an invalid size or logical sector size",
            ));
        }
        let style = u32_at(
            bytes,
            offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionStyle),
        )
        .unwrap();
        let slots = u32_at(
            bytes,
            offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionCount),
        )
        .unwrap();
        if style > 1 {
            return Err(QueryFailure::unsupported(
                "RAW or unknown partition style cannot prove a complete formatted data partition",
            ));
        }
        if slots == 0 || slots > MAX_PARTITIONS || (style == 0 && slots % 4 != 0) {
            return Err(QueryFailure::invalid(
                "invalid partition count (MBR slot count must be a positive multiple of four)",
            ));
        }
        let required = (slots as usize)
            .checked_mul(ENTRY_SIZE)
            .and_then(|size| LAYOUT_HEADER.checked_add(size))
            .ok_or_else(|| QueryFailure::invalid("partition array size overflow"))?;
        if bytes.len() < required {
            return Err(QueryFailure::invalid(
                "partition array is truncated; the header count is not fully returned",
            ));
        }
        let mut usable = (0u64, disk_size);
        if style == 1 {
            let base = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, Anonymous);
            let disk_id = guid_at(
                bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, DiskId),
            )
            .unwrap();
            let start = i64_at(
                bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, StartingUsableOffset),
            )
            .unwrap();
            let length = i64_at(
                bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, UsableLength),
            )
            .unwrap();
            let maximum = u32_at(
                bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, MaxPartitionCount),
            )
            .unwrap();
            if !valid_nonzero_guid(&disk_id)
                || start <= 0
                || length <= 0
                || maximum < slots
                || maximum > 1024 * 1024
                || start.checked_add(length).is_none()
                || (start as u64 + length as u64) > disk_size
                || start as u64 % u64::from(sector_size) != 0
                || length as u64 % u64::from(sector_size) != 0
            {
                return Err(QueryFailure::invalid(
                    "invalid GPT disk GUID, usable range, or maximum partition count",
                ));
            }
            usable = (start as u64, start as u64 + length as u64);
        }
        let mut entries = Vec::new();
        let mut numbers = HashSet::new();
        let mut partition_ids = HashSet::new();
        for index in 0..slots as usize {
            let item = &bytes
                [LAYOUT_HEADER + index * ENTRY_SIZE..LAYOUT_HEADER + (index + 1) * ENTRY_SIZE];
            let item_style =
                u32_at(item, offset_of!(PARTITION_INFORMATION_EX, PartitionStyle)).unwrap();
            let offset =
                i64_at(item, offset_of!(PARTITION_INFORMATION_EX, StartingOffset)).unwrap();
            let length =
                i64_at(item, offset_of!(PARTITION_INFORMATION_EX, PartitionLength)).unwrap();
            let number =
                u32_at(item, offset_of!(PARTITION_INFORMATION_EX, PartitionNumber)).unwrap();
            let rewrite = bool_at(item, offset_of!(PARTITION_INFORMATION_EX, RewritePartition))?;
            let service = bool_at(
                item,
                offset_of!(PARTITION_INFORMATION_EX, IsServicePartition),
            )?;
            if item_style != style {
                return Err(QueryFailure::invalid(
                    "partition entry style differs from the complete layout style",
                ));
            }
            let mut entry = PartitionLayoutEntry {
                partition_number: number,
                service,
                rewrite_partition: rewrite,
                ..Default::default()
            };
            let unused;
            if style == 0 {
                let kind = item[ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, PartitionType)];
                entry.mbr_type = Some(kind);
                entry.boot = bool_at(
                    item,
                    ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, BootIndicator),
                )?;
                let recognized = bool_at(
                    item,
                    ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, RecognizedPartition),
                )?;
                unused = kind == 0;
                entry.hidden =
                    matches!(kind, 0x11 | 0x14 | 0x16 | 0x17 | 0x1b | 0x1c | 0x1e | 0x27);
                entry.kind = if BASIC_MBR_TYPES.contains(&kind) && recognized {
                    "basic_data"
                } else if matches!(kind, 0x05 | 0x0f | 0x85) {
                    "extended"
                } else if kind == 0x42 {
                    "ldm_data"
                } else if kind == 0xef {
                    "efi_system"
                } else if kind == 0x27 {
                    "recovery"
                } else if entry.hidden {
                    "hidden"
                } else {
                    "unknown"
                }
                .into();
                if unused
                    && (recognized
                        || entry.boot
                        || u32_at(
                            item,
                            ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, HiddenSectors),
                        ) != Some(0)
                        || guid_at(
                            item,
                            ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, PartitionId),
                        )
                        .as_deref()
                            != Some("00000000-0000-0000-0000-000000000000"))
                {
                    return Err(QueryFailure::invalid(
                        "unused MBR slot contains nonempty flags or hidden-sector metadata",
                    ));
                }
            } else {
                let kind = guid_at(
                    item,
                    ENTRY_UNION + offset_of!(PARTITION_INFORMATION_GPT, PartitionType),
                )
                .unwrap();
                let id = guid_at(
                    item,
                    ENTRY_UNION + offset_of!(PARTITION_INFORMATION_GPT, PartitionId),
                )
                .unwrap();
                let attributes = u64_at(
                    item,
                    ENTRY_UNION + offset_of!(PARTITION_INFORMATION_GPT, Attributes),
                )
                .unwrap();
                unused = kind == "00000000-0000-0000-0000-000000000000";
                entry.hidden = attributes & 0x4000_0000_0000_0000 != 0;
                entry.kind = match kind.as_str() {
                    GPT_BASIC_DATA => "basic_data",
                    "c12a7328-f81f-11d2-ba4b-00a0c93ec93b" => "efi_system",
                    "e3c9e316-0b5c-4db8-817d-f92df00215ae" => "microsoft_reserved",
                    "de94bba4-06d1-4d40-a16a-bfd50179d6ac" => "recovery",
                    "5808c8aa-7e8f-42e0-85d2-e1e90434cfb3" => "ldm_metadata",
                    "af9b60a0-1431-4f62-bc68-3311714a69ad" => "ldm_data",
                    _ => "unknown",
                }
                .into();
                if !unused && (!valid_nonzero_guid(&id) || !partition_ids.insert(id.clone())) {
                    return Err(QueryFailure::invalid(
                        "GPT partition ID is empty or duplicated",
                    ));
                }
                if unused
                    && (attributes != 0
                        || id != "00000000-0000-0000-0000-000000000000"
                        || item[ENTRY_UNION + offset_of!(PARTITION_INFORMATION_GPT, Name)
                            ..ENTRY_UNION + offset_of!(PARTITION_INFORMATION_GPT, Name) + 72]
                            .iter()
                            .any(|&b| b != 0))
                {
                    return Err(QueryFailure::invalid(
                        "unused GPT slot contains nonempty attributes, identity, or name",
                    ));
                }
                entry.gpt_type = Some(kind);
                entry.gpt_partition_id = Some(id);
                entry.gpt_attributes = Some(attributes);
            }
            if unused {
                if offset != 0 || length != 0 || number != 0 || rewrite || service {
                    return Err(QueryFailure::invalid(
                        "unused partition slot contains a nonempty extent, number, or flag",
                    ));
                }
                continue;
            }
            if offset <= 0
                || length <= 0
                || (number == 0 && entry.kind != "extended")
                || (number != 0 && !numbers.insert(number))
                || offset.checked_add(length).is_none()
                || offset as u64 % u64::from(sector_size) != 0
                || length as u64 % u64::from(sector_size) != 0
            {
                return Err(QueryFailure::invalid("partition extent is negative, empty, unaligned, overflowing, or has an invalid/duplicate number"));
            }
            entry.offset_bytes = offset as u64;
            entry.size_bytes = length as u64;
            if entry.offset_bytes < usable.0 || entry.offset_bytes + entry.size_bytes > usable.1 {
                return Err(QueryFailure::invalid(
                    "partition extent exceeds disk geometry or the GPT usable range",
                ));
            }
            entries.push(entry);
        }
        entries.sort_by_key(|entry| (entry.offset_bytes, entry.partition_number));
        // Extended containers may legally enclose logical partitions. Preserve
        // them in the complete list; their kind/count always prevent eligibility.
        let data_extents: Vec<_> = entries
            .iter()
            .filter(|entry| entry.kind != "extended")
            .collect();
        if data_extents
            .windows(2)
            .any(|pair| pair[0].offset_bytes + pair[0].size_bytes > pair[1].offset_bytes)
        {
            return Err(QueryFailure::invalid("nonempty partition extents overlap"));
        }
        Ok(ParsedLayout {
            style: if style == 0 { "mbr" } else { "gpt" }.into(),
            slots,
            entries,
        })
    }

    fn bool_at(bytes: &[u8], offset: usize) -> Result<bool, QueryFailure> {
        match bytes.get(offset) {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => Err(QueryFailure::invalid(
                "partition BOOLEAN field is invalid or truncated",
            )),
        }
    }

    fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }
    fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
        Some(u64::from_le_bytes(
            bytes.get(offset..offset + 8)?.try_into().ok()?,
        ))
    }
    fn i64_at(bytes: &[u8], offset: usize) -> Option<i64> {
        Some(i64::from_le_bytes(
            bytes.get(offset..offset + 8)?.try_into().ok()?,
        ))
    }
    fn guid_at(bytes: &[u8], offset: usize) -> Option<String> {
        let b = bytes.get(offset..offset + 16)?;
        Some(format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            u32::from_le_bytes(b[..4].try_into().ok()?),
            u16::from_le_bytes(b[4..6].try_into().ok()?),
            u16::from_le_bytes(b[6..8].try_into().ok()?),
            b[8],
            b[9],
            b[10],
            b[11],
            b[12],
            b[13],
            b[14],
            b[15]
        ))
    }

    fn query_disk_number(file: &File) -> Result<u32, QueryFailure> {
        let bytes = query(file, IOCTL_STORAGE_GET_DEVICE_NUMBER)
            .map_err(|error| QueryFailure::io("IOCTL_STORAGE_GET_DEVICE_NUMBER", error))?;
        if bytes.len() < size_of::<STORAGE_DEVICE_NUMBER>()
            || u32_at(&bytes, offset_of!(STORAGE_DEVICE_NUMBER, DeviceType)) != Some(7)
        {
            return Err(QueryFailure::invalid(
                "query handle did not identify a disk",
            ));
        }
        let number = u32_at(&bytes, offset_of!(STORAGE_DEVICE_NUMBER, DeviceNumber)).unwrap();
        if number == u32::MAX {
            return Err(QueryFailure::invalid("invalid storage disk number"));
        }
        Ok(number)
    }

    fn query_geometry(file: &File) -> Result<(u64, u32), QueryFailure> {
        let bytes = query(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX)
            .map_err(|error| QueryFailure::io("IOCTL_DISK_GET_DRIVE_GEOMETRY_EX", error))?;
        let size = i64_at(&bytes, offset_of!(DISK_GEOMETRY_EX, DiskSize))
            .filter(|value| *value > 0)
            .ok_or_else(|| QueryFailure::invalid("disk geometry size is missing or nonpositive"))?
            as u64;
        let sector = u32_at(
            &bytes,
            offset_of!(DISK_GEOMETRY_EX, Geometry) + offset_of!(DISK_GEOMETRY, BytesPerSector),
        )
        .ok_or_else(|| QueryFailure::invalid("disk geometry sector size is missing"))?;
        Ok((size, sector))
    }

    fn query(file: &File, code: u32) -> io::Result<Vec<u8>> {
        let mut size = 4096usize;
        loop {
            let mut bytes = vec![0u8; size];
            let mut returned = 0u32;
            if unsafe {
                DeviceIoControl(
                    file.as_raw_handle(),
                    code,
                    null(),
                    0,
                    bytes.as_mut_ptr().cast(),
                    size as u32,
                    &mut returned,
                    null_mut(),
                )
            } != 0
            {
                if returned as usize > bytes.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "driver returned a length larger than the output buffer",
                    ));
                }
                bytes.truncate(returned as usize);
                return Ok(bytes);
            }
            let error = io::Error::last_os_error();
            if matches!(error.raw_os_error(), Some(122 | 234)) && size < MAX_REPLY_BYTES {
                size *= 2;
                continue;
            }
            return Err(error);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;

        const DISK_SIZE: u64 = 1024 * 1024;
        const START: i64 = 4096;
        const LENGTH: i64 = 512 * 1024;

        fn put32(bytes: &mut [u8], offset: usize, value: u32) {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn put64(bytes: &mut [u8], offset: usize, value: i64) {
            bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        fn entry_mut(bytes: &mut [u8], index: usize) -> &mut [u8] {
            &mut bytes[LAYOUT_HEADER + index * ENTRY_SIZE..LAYOUT_HEADER + (index + 1) * ENTRY_SIZE]
        }

        fn mbr() -> Vec<u8> {
            let mut bytes = vec![0u8; LAYOUT_HEADER + 4 * ENTRY_SIZE];
            put32(&mut bytes, 4, 4);
            let item = entry_mut(&mut bytes, 0);
            put64(
                item,
                offset_of!(PARTITION_INFORMATION_EX, StartingOffset),
                START,
            );
            put64(
                item,
                offset_of!(PARTITION_INFORMATION_EX, PartitionLength),
                LENGTH,
            );
            put32(
                item,
                offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
                1,
            );
            item[ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, PartitionType)] = 7;
            item[ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, RecognizedPartition)] = 1;
            bytes
        }

        fn guid_bytes(value: &str) -> [u8; 16] {
            let compact: String = value.chars().filter(|&c| c != '-').collect();
            let mut bytes = [0u8; 16];
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = u8::from_str_radix(&compact[i * 2..i * 2 + 2], 16).unwrap();
            }
            bytes[..4].reverse();
            bytes[4..6].reverse();
            bytes[6..8].reverse();
            bytes
        }

        fn gpt(types: &[&str]) -> Vec<u8> {
            let mut bytes = vec![0u8; LAYOUT_HEADER + types.len() * ENTRY_SIZE];
            put32(&mut bytes, 0, 1);
            put32(&mut bytes, 4, types.len() as u32);
            let base = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, Anonymous);
            bytes[base..base + 16]
                .copy_from_slice(&guid_bytes("12345678-1234-1234-1234-123456789abc"));
            put64(
                &mut bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, StartingUsableOffset),
                512,
            );
            put64(
                &mut bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, UsableLength),
                DISK_SIZE as i64 - 1024,
            );
            put32(
                &mut bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, MaxPartitionCount),
                128,
            );
            for (index, kind) in types.iter().enumerate() {
                let item = entry_mut(&mut bytes, index);
                put32(item, 0, 1);
                put64(
                    item,
                    offset_of!(PARTITION_INFORMATION_EX, StartingOffset),
                    START + index as i64 * LENGTH,
                );
                put64(
                    item,
                    offset_of!(PARTITION_INFORMATION_EX, PartitionLength),
                    if types.len() == 1 { LENGTH } else { 65536 },
                );
                put32(
                    item,
                    offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
                    index as u32 + 1,
                );
                item[ENTRY_UNION..ENTRY_UNION + 16].copy_from_slice(&guid_bytes(kind));
                let mut id = guid_bytes("89abcdef-1234-1234-1234-123456789abc");
                id[0] = index as u8 + 1;
                item[ENTRY_UNION + 16..ENTRY_UNION + 32].copy_from_slice(&id);
            }
            bytes
        }

        fn snapshot(bytes: Vec<u8>) -> PartitionLayoutSnapshot {
            PartitionLayoutSnapshot(Ok(RawSnapshot {
                disk_number: 2,
                disk_size: DISK_SIZE,
                sector_size: 512,
                layout: bytes,
            }))
        }
        fn binding() -> PartitionLayoutBinding {
            PartitionLayoutBinding {
                expected_disk_number: 2,
                volume_offset: START,
                volume_length: LENGTH,
                volume_partition: Some(
                    parse_volume_partition_snapshot(entry_mut(&mut mbr(), 0).to_vec()).unwrap(),
                ),
                bindings_unchanged: true,
            }
        }
        fn evidence(bytes: Vec<u8>) -> PartitionLayoutEvidence {
            let mut bind = binding();
            if let Some(raw) = bytes.get(LAYOUT_HEADER..LAYOUT_HEADER + ENTRY_SIZE) {
                if let Ok(volume) = parse_volume_partition_snapshot(raw.to_vec()) {
                    bind.volume_offset = volume.offset;
                    bind.volume_length = volume.length;
                    bind.volume_partition = Some(volume);
                }
            }
            finalize_partition_layout(snapshot(bytes.clone()), snapshot(bytes), bind)
        }

        #[test]
        fn query_only_layout_control_code_requests_no_read_or_write_access() {
            assert_eq!((IOCTL_DISK_GET_DRIVE_LAYOUT_EX >> 14) & 3, 0);
            assert_eq!((IOCTL_DISK_GET_PARTITION_INFO_EX >> 14) & 3, 0);
        }

        #[test]
        fn valid_single_mbr_excludes_empty_slots_and_matches_volume() {
            let result = evidence(mbr());
            assert_eq!(result.status, PartitionLayoutStatus::Confirmed);
            assert_eq!(result.partition_slots, 4);
            assert_eq!(result.partition_count, 1);
            assert!(result.has_confirmed_single_partition(), "{result:?}");
        }

        #[test]
        fn valid_single_gpt_matches_exact_extent() {
            let result = evidence(gpt(&[GPT_BASIC_DATA]));
            assert!(result.has_confirmed_single_partition(), "{result:?}");
        }

        #[test]
        fn hidden_reserved_and_recovery_partitions_are_in_complete_inventory() {
            for extra in [
                "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
                "e3c9e316-0b5c-4db8-817d-f92df00215ae",
                "de94bba4-06d1-4d40-a16a-bfd50179d6ac",
            ] {
                let result = evidence(gpt(&[GPT_BASIC_DATA, extra]));
                assert_eq!(
                    result.status,
                    PartitionLayoutStatus::Confirmed,
                    "{result:?}"
                );
                assert!(result.complete);
                assert_eq!(result.partition_count, 2);
                assert!(!result.has_confirmed_single_partition());
            }
        }

        #[test]
        fn malformed_header_count_or_style_never_looks_complete() {
            for bytes in [
                vec![0u8; LAYOUT_HEADER - 1],
                mbr()[..LAYOUT_HEADER + ENTRY_SIZE].to_vec(),
            ] {
                let result = evidence(bytes);
                assert_eq!(result.status, PartitionLayoutStatus::Invalid);
                assert!(!result.complete);
            }
            for count in [0, 1, MAX_PARTITIONS + 4, u32::MAX] {
                let mut bytes = mbr();
                put32(&mut bytes, 4, count);
                assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
            }
            for style in [2, 3, u32::MAX] {
                let mut bytes = mbr();
                put32(&mut bytes, 0, style);
                assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Unsupported);
            }
            let mut bytes = mbr();
            put32(entry_mut(&mut bytes, 0), 0, 1);
            assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
        }

        #[test]
        fn unused_slot_must_have_no_extent_number_or_flags() {
            for (offset, value) in [
                (offset_of!(PARTITION_INFORMATION_EX, StartingOffset), 512),
                (offset_of!(PARTITION_INFORMATION_EX, PartitionLength), 512),
            ] {
                let mut bytes = mbr();
                put64(entry_mut(&mut bytes, 1), offset, value);
                assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
            }
            let mut bytes = mbr();
            put64(
                entry_mut(&mut bytes, 0),
                offset_of!(PARTITION_INFORMATION_EX, PartitionLength),
                0,
            );
            assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
            let mut bytes = mbr();
            entry_mut(&mut bytes, 1)
                [ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, PartitionId)] = 1;
            assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
        }

        #[test]
        fn negative_overflow_unaligned_and_outside_extents_are_invalid() {
            for (start, len) in [
                (-512, LENGTH),
                (START, -1),
                (1, LENGTH),
                (START, 513),
                (i64::MAX - 511, 1024),
                (DISK_SIZE as i64, 512),
            ] {
                let mut bytes = mbr();
                let item = entry_mut(&mut bytes, 0);
                put64(
                    item,
                    offset_of!(PARTITION_INFORMATION_EX, StartingOffset),
                    start,
                );
                put64(
                    item,
                    offset_of!(PARTITION_INFORMATION_EX, PartitionLength),
                    len,
                );
                assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
            }
        }

        #[test]
        fn duplicate_numbers_ids_and_overlapping_extents_are_invalid() {
            let mut bytes = gpt(&[GPT_BASIC_DATA, GPT_BASIC_DATA]);
            put32(
                entry_mut(&mut bytes, 1),
                offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
                1,
            );
            assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
            let mut bytes = gpt(&[GPT_BASIC_DATA, GPT_BASIC_DATA]);
            let id = entry_mut(&mut bytes, 0)[ENTRY_UNION + 16..ENTRY_UNION + 32].to_vec();
            entry_mut(&mut bytes, 1)[ENTRY_UNION + 16..ENTRY_UNION + 32].copy_from_slice(&id);
            assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
            let mut bytes = gpt(&[GPT_BASIC_DATA, GPT_BASIC_DATA]);
            put64(
                entry_mut(&mut bytes, 1),
                offset_of!(PARTITION_INFORMATION_EX, StartingOffset),
                START,
            );
            assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
        }

        #[test]
        fn extended_unknown_hidden_and_flagged_data_never_grant_whole_scope() {
            for kind in [0x05, 0x0f, 0x85, 0x42, 0x17, 0x27, 0xef, 0xff] {
                let mut bytes = mbr();
                entry_mut(&mut bytes, 0)[ENTRY_UNION] = kind;
                assert!(!evidence(bytes).has_confirmed_single_partition());
            }
            for field in [
                offset_of!(PARTITION_INFORMATION_EX, RewritePartition),
                offset_of!(PARTITION_INFORMATION_EX, IsServicePartition),
                ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, BootIndicator),
            ] {
                let mut bytes = mbr();
                entry_mut(&mut bytes, 0)[field] = 1;
                assert!(!evidence(bytes).has_confirmed_single_partition());
            }
            let mut bytes = gpt(&[GPT_BASIC_DATA]);
            entry_mut(&mut bytes, 0)
                [ENTRY_UNION + offset_of!(PARTITION_INFORMATION_GPT, Attributes) + 7] = 0x40;
            let result = evidence(bytes);
            assert!(result.partitions[0].hidden);
            assert!(!result.has_confirmed_single_partition());
        }

        #[test]
        fn geometry_and_gpt_usable_range_are_required() {
            for sector in [0, 256, 513, 131072] {
                assert!(parse_layout(&mbr(), DISK_SIZE, sector).is_err());
            }
            let mut bytes = gpt(&[GPT_BASIC_DATA]);
            let base = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, Anonymous);
            put64(
                &mut bytes,
                base + offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, UsableLength),
                512,
            );
            assert_eq!(evidence(bytes).status, PartitionLayoutStatus::Invalid);
        }

        #[test]
        fn changed_layout_geometry_disk_number_or_outer_binding_fail_closed() {
            let mut bytes = mbr();
            bytes[offset_of!(DRIVE_LAYOUT_INFORMATION_EX, Anonymous)] = 1;
            let result = finalize_partition_layout(snapshot(mbr()), snapshot(bytes), binding());
            assert_eq!(result.status, PartitionLayoutStatus::Changed);
            let mut bind = binding();
            bind.expected_disk_number = 3;
            assert_eq!(
                finalize_partition_layout(snapshot(mbr()), snapshot(mbr()), bind).status,
                PartitionLayoutStatus::Changed
            );
            let mut bind = binding();
            bind.bindings_unchanged = false;
            assert_eq!(
                finalize_partition_layout(snapshot(mbr()), snapshot(mbr()), bind).status,
                PartitionLayoutStatus::Changed
            );
            let mut changed = snapshot(mbr());
            changed.0.as_mut().unwrap().disk_size += 512;
            assert_eq!(
                finalize_partition_layout(snapshot(mbr()), changed, binding()).status,
                PartitionLayoutStatus::Changed
            );
        }

        #[test]
        fn independent_volume_number_and_extent_must_match() {
            for number in [None, Some(0), Some(2)] {
                let mut bind = binding();
                bind.volume_partition = number.map(|number| {
                    let mut volume = bind.volume_partition.take().unwrap();
                    volume.partition_number = number;
                    put32(
                        &mut volume.raw,
                        offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
                        number,
                    );
                    volume
                });
                assert!(
                    !finalize_partition_layout(snapshot(mbr()), snapshot(mbr()), bind)
                        .has_confirmed_single_partition()
                );
            }
            let mut bind = binding();
            bind.volume_length -= 512;
            assert!(
                !finalize_partition_layout(snapshot(mbr()), snapshot(mbr()), bind)
                    .has_confirmed_single_partition()
            );
        }

        #[test]
        fn independent_volume_style_type_flags_and_extent_contradictions_are_rejected() {
            for change in 0..4 {
                let mut bind = binding();
                let volume = bind.volume_partition.as_mut().unwrap();
                match change {
                    0 => {
                        volume.partition_style = 1;
                        put32(&mut volume.raw, 0, 1);
                    }
                    1 => {
                        volume.offset += 512;
                        put64(
                            &mut volume.raw,
                            offset_of!(PARTITION_INFORMATION_EX, StartingOffset),
                            volume.offset,
                        );
                    }
                    2 => {
                        volume.raw
                            [ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, PartitionType)] =
                            0x0c
                    }
                    _ => volume.raw[offset_of!(PARTITION_INFORMATION_EX, IsServicePartition)] = 1,
                }
                let result = finalize_partition_layout(snapshot(mbr()), snapshot(mbr()), bind);
                assert_eq!(result.status, PartitionLayoutStatus::Changed, "{result:?}");
                assert!(!result.has_confirmed_single_partition());
            }
        }

        #[test]
        fn complete_volume_snapshot_equality_detects_changes_beyond_partition_number() {
            let original = binding().volume_partition.unwrap();
            let mut changed = original.clone();
            changed.raw[offset_of!(PARTITION_INFORMATION_EX, IsServicePartition)] = 1;
            assert_eq!(original.partition_number, changed.partition_number);
            assert_ne!(original, changed);
        }

        #[test]
        fn extended_container_and_its_logical_partition_remain_in_inventory() {
            let mut bytes = mbr();
            let original = entry_mut(&mut bytes, 0).to_vec();
            let container = entry_mut(&mut bytes, 0);
            container[ENTRY_UNION] = 0x0f;
            put32(
                container,
                offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
                0,
            );
            container[ENTRY_UNION + offset_of!(PARTITION_INFORMATION_MBR, RecognizedPartition)] = 0;
            entry_mut(&mut bytes, 1).copy_from_slice(&original);
            let parsed = parse_layout(&bytes, DISK_SIZE, 512).unwrap();
            assert_eq!(parsed.entries.len(), 2);
            assert!(parsed.entries.iter().any(|entry| entry.kind == "extended"));
        }

        #[test]
        fn query_permissions_unsupported_and_unavailable_are_explicit() {
            for (code, status) in [
                (5, PartitionLayoutStatus::PermissionDenied),
                (50, PartitionLayoutStatus::Unsupported),
                (21, PartitionLayoutStatus::Unavailable),
                (1460, PartitionLayoutStatus::Unavailable),
            ] {
                let error = QueryFailure::io("test query", io::Error::from_raw_os_error(code));
                let result = finalize_partition_layout(
                    PartitionLayoutSnapshot(Err(error)),
                    snapshot(mbr()),
                    binding(),
                );
                assert_eq!(result.status, status);
                assert_eq!(result.error_code, Some(code));
                assert!(!result.has_confirmed_single_partition());
            }
        }

        #[test]
        fn public_invariant_rejects_missing_or_contradictory_serialized_evidence() {
            let valid = evidence(mbr());
            assert!(valid.has_confirmed_single_partition());
            for corrupt in 0..6 {
                let mut item = valid.clone();
                match corrupt {
                    0 => item.layout_fingerprint = None,
                    1 => item.partitions[0].mbr_type = Some(0x42),
                    2 => item.partition_count = 2,
                    3 => item.binding_verified = false,
                    4 => item.checked_twice = false,
                    _ => item.partitions[0].rewrite_partition = true,
                };
                assert!(!item.has_confirmed_single_partition());
            }
            assert!(!PartitionLayoutEvidence::default().has_confirmed_single_partition());
        }

        #[test]
        #[ignore = "explicit read-only local hardware layout diagnostic"]
        fn probe_live_query_only_partition_layout() {
            for (disk_number, volume_path) in [(0u32, r"\\.\C:"), (2u32, r"\\.\E:")] {
                let disk = OpenOptions::new()
                    .access_mode(0)
                    .share_mode(7)
                    .open(format!(r"\\.\PhysicalDrive{disk_number}"))
                    .unwrap();
                let volume = OpenOptions::new()
                    .access_mode(0)
                    .share_mode(7)
                    .open(volume_path)
                    .unwrap();
                let info = query(&volume, IOCTL_DISK_GET_PARTITION_INFO_EX).unwrap();
                let volume_partition = query_volume_partition_snapshot(&volume).unwrap();
                let offset =
                    i64_at(&info, offset_of!(PARTITION_INFORMATION_EX, StartingOffset)).unwrap();
                let length =
                    i64_at(&info, offset_of!(PARTITION_INFORMATION_EX, PartitionLength)).unwrap();
                let first = query_partition_layout_snapshot(&disk);
                let second = query_partition_layout_snapshot(&disk);
                let result = finalize_partition_layout(
                    first,
                    second,
                    PartitionLayoutBinding {
                        expected_disk_number: disk_number,
                        volume_offset: offset,
                        volume_length: length,
                        volume_partition: Some(volume_partition),
                        bindings_unchanged: true,
                    },
                );
                eprintln!("query-only disk {disk_number}: {result:#?}");
                assert_eq!(result.status, PartitionLayoutStatus::Confirmed);
                assert!(result.complete && result.checked_twice);
                if disk_number == 2 {
                    assert!(result.has_confirmed_single_partition());
                } else {
                    assert!(!result.has_confirmed_single_partition());
                }
            }
        }
    }
}

#[cfg(windows)]
pub(crate) use native::{
    finalize_partition_layout, query_partition_layout_snapshot, query_volume_partition_snapshot,
    PartitionLayoutBinding,
};
