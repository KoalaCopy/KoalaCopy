# Windows 物理设备与整卡安全判定（策略 v1）

本版本的格式化资格是一次完成任务后的证据快照，不是持续监控或永久擦除授权。普通复制、按文件校验、重试和部分恢复不要求硬件进入下述受支持范围。

## 当前支持边界（USB / SD / NVMe 识别补齐后）

| 设备 | 可接受的实体证据 | 合并规则 |
| --- | --- | --- |
| 直接 ATA/SATA | 完整 ATA IDENTIFY、有效硬件 WWN 与设备关联 VPD NAA 一致 | 同 WWN 合并；不按盘符或分区计数 |
| 本机 PCI USB 主控制器下的 USB 存储，包括 USB 读卡器中的 SD 卡 | 实际磁盘接口到 PnP 节点的映射、非接口/非 hub 的物理 USB 父节点、总线 UniqueID 或有效 ContainerId | 一个外壳/读卡器的所有接口、LUN、槽位保守算一组；不同插卡不增加该读卡器的独立副本数 |
| 原生 SD | 本机 PCI SD 主控制器、`SD\\CLASS_STORAGE` 卡节点以及总线报告的 UniqueID | 使用唯一卡节点，不能仅凭控制器、插槽、型号或盘符；没有冒称直接读取了 CID |
| 本机 PCI NVMe | PCI 010802 控制器祖先加完整 4096 字节 Identify Controller 的子系统身份 | 同子系统 SN/VID/MN、NQN 或 FRU 别名合并；命名空间与 controller ID 不增加份数 |

USB 没有硬件唯一序列号但有有效物理 ContainerId 时，只确认**当前连接**。这不是插入介质的永久身份；换卡仍须原卷/文件身份与内容重新核验，重连、端口变化或身份查询失败不能沿用旧判断。复合设备按物理 USB 父节点和 ContainerId 合并；不拿 USB hub 或 PCI 上游主控制器当作存储介质 ID。

`physical_device_ids` 是同一实体的多个别名或保守共享分组，**数组长度不是物理盘数量**。先对源和全部目标的别名建连通分量，再计完整源外副本。即使中间目标失败、身份未确认或本身不计数，它揭示的关联也不能丢掉：A 与 B 共享标识、B 与 C 共享标识时，A/B/C 只属于一个分组。GUI、核心和报告使用相同规则。

设备关联的 VPD EUI/NAA 仅作为跨路径合并别名，不能单独证明物理独立。USB 桥能透传标准 ATA/NVMe 查询时，追加与直连路径相同的底层别名；不会发厂商写入或修改协议。无法识别的桥转换、聚合、多主机/远程转发拓扑不构成兼容认证。已识别的虚拟、网络、USB/IP、RAID、Storage Spaces、NVMe-oF 和不支持的 SR-IOV 模式保持未知或明确排除。

ACPI-only 主控制器路径、原生 MMC/eMMC、SAS、1394，以及字段缺失、查询权限不足或驱动不支持的设备仍可能为未知；不通过增加 bus 白名单、拼接端口号来绕过。详细解析规则分别见 [usb-sd-identity.md](../docs/usb-sd-identity.md) 和 [nvme-identity.md](../docs/nvme-identity.md)。

## 整卡和最终复核仍需满足的条件

- `GetVolumePathNameW` 与卷 GUID 确认实际卷根；子目录、DCIM、单文件和 SUBST 目录不能冒充整卷。卷只有一个 disk extent，盘号只用于本次查询，不能作为稳定身份。
- 用 `desiredAccess=0` 查询句柄读取两次完整 `IOCTL_DISK_GET_DRIVE_LAYOUT_EX`，并与两次卷侧分区信息、extent 交叉核验。无需为了此元数据查询申请整盘内容读取权限；其他驱动实际拒绝时仍明确返回权限不足。所有未挂载、隐藏、EFI/MSR/恢复分区保留在证据中，唯一有效普通数据分区才可能证明整卡范围；多分区、布局未知、启动/服务标记或系统卷不授予整卡资格。解析规则及 SDK 依据见 [partition-layout.md](../docs/partition-layout.md) 和 [partition-layout-permissions.md](../docs/partition-layout-permissions.md)。
- USB/SD/NVMe 还要有完整兄弟磁盘接口清单，且同组仅一个有介质的磁盘。明确报告无介质的空槽不算第二张卡；无法查询、掉线或异常返回不能当成空槽。
- NVMe 额外要求 NN 为 1，且没有多端口、多控制器或 ANA；一卷有一个分区不代表已经覆盖多命名空间设备。
- 保留磁盘接口句柄、前后重查接口映射、PnP 父链、设备响应、卷 GUID 和 extents，防止热插拔复用盘号。最终判定和报告导出前后还会重新核对源和目标设备证据；已观测到的变化会撤销资格。
- 整卡清单、源最终复读、逐文件无缓存读回、至少两份源外独立副本、全部所选目标完成、必需 MHL 和本地持久记录仍是必要条件。单次设备查询永远不授予格式化资格。

## 软件验收和硬件验收

自动化覆盖 USB 多接口/LUN/槽位、缺失序列号、虚拟远程父链、原生 SD UniqueID、NVMe 多命名空间/控制器、无效响应、跨别名传递合并、目标顺序、同盘分区以及连接变化后撤销。正面内容安全测试使用明确标注的合成设备证据。

本机现有 NVMe 系统 SSD、包含空槽/有介质槽的 USB 读卡器、东芝 USB 移动硬盘及希捷 USB 移动硬盘。四个卷已通过普通权限元数据双次查询，实体分组彼此不同；E: 的唯一数据分区已得到确认。F: 数据分区带启动标记、H: 含 MSR 和数据分区，二者可以作为目标，但不作为整卡源范围。原生 SD、NVMe 多命名空间/多控制器、跨桥别名、实际拔盘换卡/断电仍未完成实物验收。真实目标复制和恢复结果记录在 P0 交付文档，不把合成 fixture 冒充硬件测试。

2026-12-05 已完成真实 E: 整卡到 F:/H: 的正面验收：144 个文件、7,108,055,446 字节，两目标无缓存读回、最终源复核和额外严格 MHL 验证通过，完成时计为两份源外独立副本并满足格式化判据。源卡保持只读，目标使用新建目录。详见 [P0 验收记录](../docs/p0-requirements.md)。目标文件系统无法精确保留源时间时记录警告，MHL 使用目标实际时间；本判据不等于承诺完整保存所有文件系统元数据。

可用 `koalacopy topology <路径> --json` 只查询设备元数据，不遍历或哈希素材；返回 `media_contents_read=false` 和 `safe_to_format=false`。可复跑脚本为 [test-device-topology.ps1](../scripts/test-device-topology.ps1)，原始硬件标识留在本地 private JSON，摘要不公开序列号。

Windows NTFS/ReFS 源还通过 `FindFirstStreamW` / `FindNextStreamW` 枚举文件和目录的 `$DATA` 流。发现非默认流（ADS）或枚举失败会明确记录未复制范围、取消整卡资格；普通主数据流复制仍可完成。只有已经确认是 FAT/FAT32/exFAT 的文件系统可按无 ADS 处理。v1 不复制 ADS，也不默认把 ADS 当成垃圾。

## 官方接口依据

- [Working with NVMe Drives](https://learn.microsoft.com/en-us/windows/win32/fileio/working-with-nvme-devices)：namespace 与 PhysicalDrive 的关系。
- [STORAGE_PROTOCOL_ATA_DATA_TYPE](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ne-winioctl-storage_protocol_ata_data_type)：ATA Identify 查询方式和系统要求。
- [IDENTIFY_DEVICE_DATA](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ata/ns-ata-_identify_device_data)：硬件序列号、型号和 WWN 字段。
- [IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_volume_get_volume_disk_extents)：卷到磁盘 extent 的映射。
- [IOCTL_DISK_GET_DRIVE_LAYOUT_EX](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_disk_get_drive_layout_ex)：分区布局与读取权限要求。
- [FindFirstStreamW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirststreamw)：文件和目录数据流枚举及错误语义。
