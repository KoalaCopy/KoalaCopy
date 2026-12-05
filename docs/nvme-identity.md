# Windows NVMe identity and physical grouping

Implementation: `crates/koalacopy-vfs/src/nvme_identity.rs`. Evidence and sources checked on 2026-12-05.

## Interface and required integration

`inspect_nvme_evidence(&File, descriptor_text: &str) -> Result<NvmeIdentityEvidence, String>` returns aliases of **one NVM subsystem**, not a list of independent devices. Its evidence also contains vendor IDs, model, serial, version, optional subsystem NQN/FRU identifier, namespace capacity (`namespace_count`), multi-port/controller flags and `whole_subsystem_scope_possible`.

An `Ok` result is conditional on the caller independently proving a direct, local physical PCI NVMe ancestry. Controller Identify cannot prove this: a virtual or remote storage stack can synthesize an Identify response. `device_topology` must combine this module with `pnp_identity`, reject uncertain/virtual/remote/RAID ancestry, and retain a complete sibling-disk inventory. Neither a bus-type label nor a blacklist is sufficient positive evidence.

`descriptor_text` is the hardware storage descriptor's vendor/model text, not the Windows driver's provider name: a legitimate Microsoft StorNVMe driver is not evidence of virtual media. Errors remain explicit unknown/unproven identity, never a fallback to a disk number or namespace identifier.

The caller must merge overlapping alias sets **transitively**. For example, A shares a serial alias with B and B shares an NQN with C: all three belong to the same conservative group even if A and C have no direct shared key. Count connected groups, never returned keys. The physical number is used only to open the query handle; it is not part of any identity key.

## Official sources and query contract

- Microsoft: [Working with NVMe drives](https://learn.microsoft.com/en-us/windows/win32/fileio/working-with-nvme-devices), including the Identify Controller example.
- Microsoft: [STORAGE_PROTOCOL_SPECIFIC_DATA](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-storage_protocol_specific_data), [STORAGE_PROTOCOL_DATA_DESCRIPTOR](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-storage_protocol_data_descriptor), and [IOCTL_STORAGE_QUERY_PROPERTY](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_storage_query_property).
- Microsoft: [NVME_IDENTIFY_CONTROLLER_DATA](https://learn.microsoft.com/en-us/windows/win32/api/nvme/ns-nvme-nvme_identify_controller_data), for SN/MN, CMIC, controller type and namespace fields.
- NVM Express: [Base Specification revision 1.4c](https://nvmexpress.org/wp-content/uploads/NVM-Express-1_4c-2021.06.28-Ratified.pdf), Figure 251 and sections 7.9–7.11. This is the explicitly reviewed baseline, not a claim that revision 1.4c is the latest NVMe release.

The implementation issues only `IOCTL_STORAGE_QUERY_PROPERTY` with `StorageAdapterProtocolSpecificProperty`, `PropertyStandardQuery`, `ProtocolTypeNvme`, `NVMeDataTypeIdentify` and controller CNS `1`. It requests 4,096 bytes. There is no write, format, namespace-management, firmware or vendor pass-through command. The caller can supply a query-only handle with desired access zero.

The Windows response descriptor is decoded as little-endian bytes, without unaligned casts. The parser checks the SDK layout, returned buffer size, descriptor version and size, protocol/data type, controller selector, reserved/completion fields, alignment and overflow-safe data boundaries. It requires the complete 4,096-byte controller response. The implementation follows Microsoft's example, which requires descriptor `Version == Size == 48`; that page's prose describing `Size` as including protocol data is inconsistent with the example. The local hardware response matched the example. Other descriptor forms remain unsupported until reviewed.

## Identity semantics and conservative rejection

The reviewed NVMe specification assigns SN and MN to the **subsystem**, not each namespace. Subsystem NQN is the preferred identifier; the legacy identifier combines vendor and subsystem serial/model information. The optional FRU global identifier must be shared by controllers in one field-replaceable unit. These definitions support grouping; they do not establish independent power, controller, enclosure or physical failure domains by themselves.

The module returns the exact vendor/serial/model composite, the exact NQN when available, and an optional valid FRU alias. A separate vendor/serial collision alias deliberately merges case/spacing/model variants rather than letting them inflate the replica count. Model and serial delimiters are hex-encoded to avoid ambiguous concatenation. Firmware, CNTLID, namespace count, NSID, NGUID, EUI64 namespace identifiers, volume IDs, drive letters and `PhysicalDriveN` are never independence keys.

NQN bytes are preserved without case folding or trimming. The parser supports printable ASCII NQNs, including spaces inside the unique suffix, with valid authority syntax, NUL termination and the 223-byte limit. Unicode NQNs remain explicitly unsupported rather than normalized. Empty NQN is allowed only for an older, single-controller/port profile; revision 1.2.1 or later must supply NQN. A multi-port, multi-controller or ANA-capable response lacking a shared NQN is rejected.

The following also fail closed:

- Truncated or malformed protocol responses, invalid VID/SSVID, non-ASCII or incorrectly padded SN/MN, known placeholder identities and invalid namespace capacity.
- CMIC bit 2, which Microsoft and the reviewed NVMe specification define as association with an SR-IOV **virtual function**. It is distinct from OACS bit 7, which advertises virtualization-management support; that supported-but-unhandled topology is conservatively rejected too.
- Discovery/administrative controller types, missing controller type on NVMe 1.4+, unknown capability bits or a future major revision not covered by this parser.
- Nonzero NVMe-over-Fabrics-specific data, known virtual/cloud vendor IDs, and descriptor/NQN evidence of virtual, remote or aggregated storage. These rejection heuristics supplement the mandatory PnP proof; they do not replace it.

`namespace_count` is the controller's NN field, a supported namespace capacity rather than proof that every namespace is active. Values above one prevent `whole_subsystem_scope_possible`. The flag is also false for multiple ports/controllers or ANA support. A true value is only a necessary precondition: the caller still has to verify physical group siblings, all relevant partitions and source inventory. One partition on one namespace is not automatically an entire NVMe device.

## Verification and hardware acceptance

Pure parser tests exercise descriptor bounds, invalid query selections, malformed identities and NQNs, unsupported virtualization/remote modes, multipath/namespace merging, model/serial aliases, FRU grouping, raw NQN case/space preservation and arbitrary hostile buffers.

```powershell
cargo test -p koalacopy-vfs nvme_identity
```

The real-device probe is ignored by default and requires an explicit disk number:

```powershell
$env:KOALACOPY_NVME_PROBE_DISK_NUMBER = '0'
cargo test -p koalacopy-vfs nvme_identity::tests::local_nvme_read_only_probe -- --ignored --nocapture
Remove-Item Env:KOALACOPY_NVME_PROBE_DISK_NUMBER
```

The opt-in probe opens the selected device with desired access zero and sharing enabled, queries twice, and checks that grouping aliases remain the same. It prints only model/version/namespace count and evidence counts, not serial or NQN values.

On the available Windows machine, the query-only test used a KIOXIA EXCERIA PLUS G3 SSD: 4,144 returned bytes, descriptor 48/48, protocol 3, Identify type 1, CNS 1, data offset 40, data length 4,096, NVMe 1.4, CMIC 0, controller type 1, NN 1 and zero Fabrics-specific bytes. Its NQN contains legal spaces inside the unique suffix; a dedicated regression preserves those bytes.

This confirms the read-only query and parser on one local drive. It does not accept physical two-drive independence, multi-namespace/multi-controller hardware, SR-IOV, NVMe-oF, USB-to-NVMe bridges, device removal/replacement, or power-loss behavior. Unsupported hardware remains unknown. The root topology integration must be tested separately with its PnP proof and final-state recheck.
