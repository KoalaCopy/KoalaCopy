# Windows 分区布局查询：权限、绑定与验收边界

只读核查日期：2026-12-05。此次没有刷新设备、更新分区缓存、挂载分区、读写用户素材或调用修改布局的接口。

## 原因和最小修复

旧路径先用 `GENERIC_READ` 重新打开 `\\.\PhysicalDriveN`，再请求 `IOCTL_DISK_GET_DRIVE_LAYOUT_EX`。本机非提升权限下，这次重新打开返回错误 5，查询尚未发出。因此，错误不能解释为“读取完整分区布局必然需要管理员权限”。

最小方案是在已经成功打开、保持持有的零访问权限查询句柄上发出 `IOCTL_DISK_GET_DRIVE_LAYOUT_EX`。若具体驱动仍拒绝或返回不完整数据，应保留“完整分区范围未知”，不要拿已挂载卷数补足，也不要自动请求提升权限。

微软官方 [winioctl.h 固定版本](https://github.com/microsoft/win32metadata/blob/d31cac6680cadbaf39045301128048baccec92d2/generation/WinSDK/RecompiledIdlHeaders/um/winioctl.h#L8522) 定义：

```c
#define IOCTL_DISK_GET_DRIVE_LAYOUT_EX CTL_CODE(IOCTL_DISK_BASE, 0x0014, METHOD_BUFFERED, FILE_ANY_ACCESS)
```

这是 `microsoft/win32metadata` 的 commit `d31cac6680cadbaf39045301128048baccec92d2`。磁盘设备类型为 7、方法为 0、访问位为 0，因此值为 `0x00070050`。当前项目 `windows-sys 0.61.2` 的常量为十进制 `458832`，一致。

[Microsoft IOCTL 编码文档](https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/defining-i-o-control-codes) 定义访问位在 bit 14–15：`FILE_ANY_ACCESS` 允许已有句柄提交该 IOCTL。**设备 ACL 和驱动仍可执行更严格检查**，因此不能推广为“所有驱动或用户均无需权限”。

另一个官方 [Win32 GET_DRIVE_LAYOUT_EX 页面](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_disk_get_drive_layout_ex) 的说明文字仍要求 read access，与上述头文件及本机实测不同。实现依据已核实的控制码和实际调用结果，并保留驱动拒绝时的明确失败；不凭页面文字预先申请额外权限。

## 本机非提升权限实测

使用 `CreateFileW`：desired access `0`、share `FILE_SHARE_READ | FILE_SHARE_WRITE`、`OPEN_EXISTING`。随后仅发出下列读取元数据的 IOCTL：

| IOCTL | 控制码访问位 | NVMe 系统盘 | USB 读卡器中有介质的槽位 |
| --- | --- | --- | --- |
| `DISK_GET_DRIVE_LAYOUT_EX` | ANY | 成功，624 bytes | 成功，624 bytes |
| `DISK_GET_PARTITION_INFO_EX` | ANY | 成功，144 bytes | 成功，144 bytes |
| `DISK_GET_DRIVE_GEOMETRY_EX` | ANY | 成功，112 bytes | 成功，112 bytes |
| `STORAGE_GET_DEVICE_NUMBER` | ANY | 成功，12 bytes | 成功，12 bytes |
| `STORAGE_GET_DEVICE_NUMBER_EX` | ANY | 成功，40 bytes | 成功，40 bytes |
| `DISK_GET_LENGTH_INFO` | READ | 错误 5 | 错误 5 |

几何查询返回的介质大小分别为 2,000,398,934,016 和 124,675,686,400 bytes，逻辑扇区大小均为 512。完整布局在各自同一持有句柄上连续读取两次，结果相同。

- NVMe 返回 GPT、4 个有效分区，包含 EFI、MSR、系统数据、Recovery，不能视作唯一数据分区。
- USB 读卡器有介质槽位返回 MBR、4 个表项，其中 1 个有效 `0x07` 分区、3 个全空表项。有效分区从 16,777,216 开始，长度 124,658,909,184 bytes。
- 在对应 `E:` 卷的零访问权限句柄上请求 `GET_PARTITION_INFO_EX`，同样成功，且分区号、样式、偏移、长度、类型与磁盘完整布局一致。

这些观测证明当前驱动组合的查询路径可用；未验证其他驱动、MBR extended/logical 实盘、设备拔插、并发重新分区或突然断电。

## 完整布局的解析和绑定要求

[DRIVE_LAYOUT_INFORMATION_EX](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-drive_layout_information_ex) 包含可变长分区数组。MBR 的 `PartitionCount` 是 4 的倍数，未使用表项类型为零，因此不能将原始 count 直接当有效分区数。[GET_DRIVE_LAYOUT_EX](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_disk_get_drive_layout_ex) 涵盖 primary 和 logical 分区；即便没有盘符也不能忽略非空表项。[驱动接口文档](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntdddisk/ni-ntdddisk-ioctl_disk_get_drive_layout_ex) 要求调用方处理缓冲区不足，按需增大输出空间。

最小可信读取顺序：

1. 持有源卷句柄，获取单一 volume extent；持有由该 extent 解析的磁盘查询句柄，并核对设备号、已验证实体身份和实时 PnP 接口映射。
2. 从同一个磁盘句柄读取 geometry 和完整 layout；从同一个卷句柄读取 partition info。对成功调用仍检查实际返回长度，不能把分配缓冲区中未返回的零填充当证据。
3. 严格解析完整 header、样式及全部声明的表项；采用溢出安全的 count/offset/length 运算，并检查偏移、正长度、扇区对齐和磁盘大小边界。混合样式、截断、畸形空表项或未知布局均不能认定完整。
4. 当前范围只允许一个受支持的普通数据分区，且其分区号、样式、类型、offset/length 与卷侧信息及 volume extent 全部一致。Extended、LDM、系统/恢复/服务分区和未知类型不应被“只剩一个可挂载分区”的逻辑掩盖。
5. 读取后再次核对同一磁盘句柄的 layout/geometry、同一卷句柄的 partition info/extents、实时实体/PnP 绑定及原路径的 volume GUID。任一变化、设备错误或不完整库存均保持范围未知。任务完成时仍需重新检查。

不能在中途丢弃原句柄，再仅按相同 `PhysicalDriveN` 重开并默认是同一设备；盘号可以复用。分区 GUID、磁盘签名和 Windows device number 可用于此次调用的交叉绑定，不能替代物理分组证据。

多次匹配快照可发现观测期间的变化，并不提供跨所有调用的原子事务，也不能证明外部原始扇区改写必然已反映到内核缓存。本流程不调用 `IOCTL_DISK_UPDATE_PROPERTIES` 或 provider refresh。

## 为什么本轮不引入 WMI fallback

只读 `MSFT_Disk` / `MSFT_Partition` 在本机确实能列出无盘符的隐藏分区，包括没有 `AccessPaths` 的 MSR。这优于统计 mounted volumes，但不是独立的物理完整性证明：

- [MSFT_Disk](https://learn.microsoft.com/en-us/windows-hardware/drivers/storage/msft-disk) 表示 Windows 逻辑磁盘；`NumberOfPartitions` 是 provider 的分区数量。相等计数不能单独排除缓存过期、关联误配或布局变更。盘号不是持久身份，`UniqueId` 的格式也不是固定等同于某一种 VPD/EUI 表示。
- [MSFT_Partition](https://learn.microsoft.com/en-us/windows-hardware/drivers/storage/msft-partition) 的隐藏分区可能不出现在卷枚举中。实际 CIM schema 还存在类型/缺省差异：本机 Disk `OperationalStatus` 为数组，在线值为 53264；MBR 分区 `IsHidden` 为 null，不能无条件按 false 或按 GPT 语义处理。
- 原生 COM [IEnumWbemClassObject::Next](https://learn.microsoft.com/en-us/windows/win32/api/wbemcli/nf-wbemcli-ienumwbemclassobject-next) 可能返回部分结果或超时；只有明确完成的枚举能用于计数。权限、超时、字段解析和 provider 失败不能降格为空列表。

当前需求通过已有零访问权限句柄的原生完整布局查询即可满足；因此不额外加入 provider 缓存、COM schema 和双重绑定的复杂性。若未来某驱动只允许 provider 查询，应单独设计并验收其完整性与设备绑定，而不是让它静默替代失败的原生证据。
