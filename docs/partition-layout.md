# 只读分区布局证据

`koalacopy-vfs::partition_layout` 用当前已打开的磁盘查询句柄读取完整分区表。它不依赖 PowerShell、WMI、挂载卷数量或盘符列表，也不执行刷新、格式化、更新或写盘操作。

## 权限边界

原问题发生在打开物理盘时额外要求 `GENERIC_READ`。Windows SDK 中 `IOCTL_DISK_GET_DRIVE_LAYOUT_EX`、`IOCTL_DISK_GET_PARTITION_INFO_EX` 的访问位均为 `FILE_ANY_ACCESS`；本机普通权限、`desiredAccess=0` 的共享查询句柄可以调用它们。实现复用该句柄，不申请磁盘内容读取权限。SDK、Microsoft 文档差异及本机核验见 [权限调查](partition-layout-permissions.md)。

这不表示所有驱动/策略都必须允许普通用户查询。实际拒绝权限保留 `permission_denied` 与原生错误码；不支持为 `unsupported`，无介质、驱动超时或暂不可用为 `unavailable`。这些状态都不能生成整卡资格，也不会自动请求提权。

## 查询顺序与绑定

上层先取得物理实体与卷 extent。每份 `PartitionLayoutSnapshot` 在同一个持有句柄上读取设备号、磁盘几何、完整布局，再复查设备号与几何。上层在两份快照之间及之后复查物理身份、卷设备号、extent、卷 GUID 和卷分区信息，然后通过 `PartitionLayoutBinding` 传入是否一致。

设备号只用于当前句柄与卷的关联，不能当永久硬件 ID。两份快照的磁盘号、总大小、逻辑扇区大小和全部返回布局字节必须相同；两份卷侧 `IOCTL_DISK_GET_PARTITION_INFO_EX` 返回也保留完整字节作一致性比较。最终再把卷侧 style、编号、范围、类型、GUID、属性和标记与磁盘布局交叉匹配。任何检测到的绑定变化返回 `changed`。布局记录 SHA-256，供报告辨认此次观察。驱动查询失败、截短、计数不完整均不会被当作空盘或单分区。

IOCTL 返回所有主分区及逻辑分区，因此 EFI、MSR、恢复、隐藏、未知类型和没有盘符的分区也在检查范围内。[完整布局 IOCTL](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_disk_get_drive_layout_ex)。

## 解析和整卡资格

- 完整头与数组必须覆盖声明的计数；最多 4096 个 slot，返回缓冲最多 2 MiB。MBR slot 数需是正的 4 的倍数；unused slot 只有类型、范围、编号及相关元数据均为空才可忽略。
- 整表和条目 style 必须一致。范围需为正、按逻辑扇区对齐、无整数溢出、不超出几何大小及 GPT usable range。非容器分区之间不得重叠；GPT ID 必须有效且不重复。扩展分区容器保留在清单中，不误算成一个普通数据卷。
- `partition_count` 是所有非空条目数，`partition_slots` 是驱动声明的 slot 数。二者不能混用；一个普通 MBR 卡可能是 4 个 slot、1 个非空分区。[布局结构定义](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-drive_layout_information_ex)。
- 只有一个有效普通数据分区、编号/offset/length 与当前卷完全一致，才可能 `single_data_partition=true`。MBR 类型仅接受 `01/04/06/07/0b/0c/0e` 且驱动识别为已知分区；GPT 仅接受 Basic Data GUID，属性为零。隐藏、service、boot、rewrite 标记均保守不授予资格。
- 多一个 EFI、MSR、恢复或隐藏分区也会撤销单分区资格。RAW、未知分区表、扩展容器、LDM、未知数据类型不被简化为“唯一挂载卷”。这些限制不妨碍普通复制。

对外 `PartitionLayoutEvidence::has_confirmed_single_partition()` 同时核验状态、查询方法、完整性、两次检查、绑定结果、fingerprint、计数、类型、标记、编号和 exact extent；不能仅凭保存的布尔值放行。历史 JSON 缺字段默认不符合要求。分区布局只是整卡资格的一部分；上层仍须证明源范围、介质身份、独立完整副本、读回、MHL 和持久化证据。

## 验证范围

纯回归包含正确 MBR/GPT、MBR 空 slot、额外隐藏/EFI/MSR/恢复分区、头/数组截短、异常计数、style 矛盾、零/负/越界/未对齐/溢出范围、重复编号/GUID、重叠、扩展/未知类型、数据分区标记、绑定变化、两次布局不同、权限错误及旧/矛盾报告字段。

显式只读探针针对本次机器的系统盘与 E: 所在卡测试 query-only 句柄；常规测试不运行该固定硬件探针，也不写用户盘。其他控制器、访问控制策略与拔插变化仍需真实硬件验收。当前调用遵从同步 Windows 存储驱动的完成/超时行为；本模块没有新建可无限积累的后台查询线程。

本次定向验证 **18 项通过**（17 项纯回归 + 1 项只读探针）。实际系统盘得到完整的 4 个 GPT 分区，包含 EFI、MSR、数据和恢复分区，整卡单分区条件为 false；E: 卡得到 4 个 MBR slot、1 个有效数据分区，两轮布局与卷侧证据一致，单分区条件为 true。这仅确认分区范围，最终格式化资格仍由完整安全策略计算。

```powershell
cargo test -p koalacopy-vfs partition_layout
cargo test -p koalacopy-vfs partition_layout::native::tests::probe_live_query_only_partition_layout -- --ignored --nocapture
```
