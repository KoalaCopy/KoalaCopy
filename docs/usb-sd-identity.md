# Windows USB、原生 SD 与 NVMe 的 PnP 实体证据

本文说明 `crates/koalacopy-vfs/src/pnp_identity.rs` 的判定边界。查询只读，不重新扫描总线、不挂载、不弹出、不改写介质。PnP 证据用于物理副本分组；它本身不证明媒体已复制，也不会单独授予格式化资格。

## 查询与关联

1. `SetupDiGetClassDevsW` 使用 **设备接口类** `GUID_DEVINTERFACE_DISK`，加 `DIGCF_PRESENT | DIGCF_DEVICEINTERFACE` 枚举当前启用的磁盘接口。
2. `SetupDiGetDeviceInterfaceDetailW` 同时取得接口路径与磁盘 `DEVINST`。用 access mask 为 `0` 的共享句柄，只发 `IOCTL_STORAGE_GET_DEVICE_NUMBER`，把卷 extent 中的磁盘号关联到当前接口。
3. 用 `CM_Get_Parent` 逐级追溯至 `HTREE\ROOT\0`；读取实例 ID、硬件/兼容 ID、服务、描述、`CM_DRP_CAPABILITIES` 与 `DEVPKEY_Device_ContainerId`。属性类型、长度、UTF-16、祖先深度及环均检查。出现断开、移除中或问题状态则不采纳。
4. 连续做两次完整枚举，比较接口、实例、祖先与属性；再对仍打开的第一批接口句柄查询磁盘号。变化时有限重试，仍变化就返回错误。磁盘号、devnode 句柄和接口路径只用于此次关联，**不成为物理身份 key**。
5. 对别名与实体实例作传递合并，得到 `related_disk_numbers`。即使某个兄弟 LUN 因 virtual/RAID 等信号不被允许计作副本，原始祖先关联仍保留在范围清单中，不能因为分类拒绝而把它遗漏。枚举中的任何接口无法完整读取，会使 `complete_disk_inventory=false`；可以保留已经证明的实体分组，但不能据此证明整设备范围。

Microsoft 明确指出当前接口列表是时间点快照，接口启用不等于介质在线，枚举和打开之间可能热插拔。因此这里没有承诺无限期锁定设备；上层还会复查 extent、卷身份、媒体内容及目标身份。[Disk Enumeration](https://learn.microsoft.com/en-us/windows/win32/fileio/disk-enumeration)、[GUID_DEVINTERFACE_DISK](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/guid-devinterface-disk)、[Device Interface Enumeration](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/enumerating-installed-device-interface-classes)、[Determining the Parent](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/determining-the-parent-of-a-device)。

## USB：按整个读卡器或外壳合并

先找到最接近存储节点、不是 `MI_` 接口的 `USB\VID_xxxx&PID_xxxx\instance` 父节点；USBSTOR 节点、接口节点、端口生成实例或 USB hub 本身都不能替代存储实体。

另外必须存在本机 PCI USB 主控制器：最近 PCI 祖先的硬件/兼容 ID 包含 class `0C03`。只有 ROOT 软件总线、未知 USB/IP 重定向或 ACPI-only host 时拒绝；不因长得像 USB 的 VID/PID 与序列号直接放行。已知 `USBIP`、`VHCI`、`USBREDIR`、`TCPUSB`、`RDPDR` 及虚拟/远程/RAID 信号也会拒绝。Windows 官方列出的 USB 控制器兼容 ID 包括 `PCI\CC_0C03` 与 `PCI\CC_0C0330`。[Microsoft USB installation topology example](https://learn.microsoft.com/en-us/windows/client-management/client-tools/manage-device-installation-with-group-policy)。

| 证据 | 返回 scope | 分组别名 |
| --- | --- | --- |
| 物理 USB 父节点具有 `CM_DEVCAP_UNIQUEID` | `HardwareUnique` | `windows-usb-unique:<完整大写实例 ID>`；有有效容器时同时附加容器 key |
| 未证明 UniqueID，但父节点有有效非系统容器 | `LiveConnection` | 仅 `windows-pnp-container:<小写 GUID>` |
| 只有端口生成实例、USBSTOR serial、空/系统容器等 | `Unknown` | 无可计数物理 key |

`CM_DEVCAP_UNIQUEID` 是总线报告的唯一性承诺。普通实例 ID 可能包含位置；不得把它等同硬件序列号。无 UniqueID 的容器可能由 Windows 为连接生成，因此这里只说明**当前连接**，不承诺换端口、拔插、重启后的永久稳定性。[Instance IDs](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/instance-ids)、[USB container assignment](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/how-usb-devices-are-assigned-container-ids)。

容器 key 在 USB、原生 SD 等 transport 之间使用相同前缀。硬件 key 与容器 key 都保留，任一重叠都必须传递合并，不能取“第一个 ID”分别计数。这样多接口、多 LUN、多个槽位，以及通过共同容器暴露的多个功能只算一组。零 GUID 和系统容器 `00000000-0000-0000-ffff-ffffffffffff` 不作为设备 key。[Container IDs](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/container-ids)、[System container definition](https://learn.microsoft.com/en-us/windows-hardware/test/hlk/api/productinstancefindtargetfromcontainer-method)。

USB 组标识**读卡器/外壳**，并不声称取得了其中 SD 卡的 CID。空槽仍在 `related_disk_numbers` 中；是否确实无介质交由上层当前几何查询。只有完整槽位清单、明确仅一份当前介质、唯一完整数据分区，才能继续判断源整卡范围。多个有介质的 LUN 不能把其中一个卷当整张卡。

## 原生 SD：必须是卡，而不是插槽或控制器

原生 SD 正面路径需同时满足：

- 祖先中没有 USB；USB 读卡器始终走 USB 整体分组。
- 存在 SD memory 卡节点，实例的设备部分符合 `SD\VID_<2 hex>&OID_<4 hex>&PID_...`，兼容 ID 包含 `SD\CLASS_STORAGE`。
- 此卡节点具有总线报告的 `CM_DEVCAP_UNIQUEID`；型号、OID、PID 或槽位实例单独不足。
- 最近 PCI 祖先为 SD host class `0805`。本机微软原生 `C:\Windows\INF\sdbus.inf` 的标准 SD host 匹配项是 `PCI\CC_080500` / `PCI\CC_080501`（108–109 行），描述为 `SDA Standard Compliant SD Host Controller`（634–635 行）；这些行号为本次检查版本，不作为运行时依赖。

通过后返回 `windows-sd-card-unique:<完整大写卡实例 ID>`，有效非系统容器也作为共同别名。这里依据 Windows 原生 SD 总线的卡实例与 UniqueID；**没有读取原始 CID 寄存器**，不把 VID/OID/PID 当 CID。Microsoft 说明 SD memory 与 SDIO 的 ID 结构不同，原生 SD host 可直接连接 PCI 总线。[SD identifiers](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/identifiers-for-secure-digital--sd--devices)、[SD driver stack](https://learn.microsoft.com/en-us/windows-hardware/drivers/sd/sd-card-driver-stack)、[PCI class-compatible ID syntax](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/identifiers-for-pci-devices)。

SDIO、缺 UniqueID 的卡、原生 MMC，以及仅有 ACPI host 的 SD/USB 暂不通过此路径。Windows 确实支持 ACPI 枚举的 USB/SD host；当前限制属于本实现尚未审核的证据路径，不等于硬件有故障。[ACPI USB host controllers](https://learn.microsoft.com/en-us/windows-hardware/drivers/bringup/other-acpi-namespace-objects)、[ACPI device IDs](https://learn.microsoft.com/en-us/windows-hardware/drivers/bringup/device-management-namespace-objects)。普通复制不受身份判定 Unknown 影响。

## NVMe：PnP 只证明路径，Identify 才提供分组身份

NVMe 的最近 PCI 祖先必须是 class `010802`，整条祖先链不能含已知虚拟、云、远程、RAID 或 USB 重定向证据。确认后只给出 `native_pci=true` 和 PCI 实例用于复查，**不会把 PCI 地址、namespace 或磁盘号加入物理 key**。实际分组由 `nvme_identity.rs` 的 Controller Identify / subsystem 证据完成；同一控制器的多个 namespace 会进入相同 sibling 清单。

## 已验证与尚未覆盖

- 纯分类回归覆盖 USB 双 LUN、复合接口、独立 USB、端口/container 变化、无序列号 live scope、乱序传递别名、USBSTOR-only 拒绝、系统容器拒绝、native SD 唯一性与 SDIO 拒绝、USB SD 路由、PCI NVMe namespace 合并、虚拟/云/远程拒绝、软件 USB/IP 假节点，以及被拒绝的兄弟 USB LUN / NVMe namespace 仍在范围清单内。
- 本机只读实测：一个 KIOXIA NVMe 的磁盘接口追溯到 PCI class `010802`；同一个 USB 读卡器的两个 LUN 得到相同 UniqueID 父节点与 ContainerId，清单完整，正确合并。实际标识不写入本文。
- 未做真实拔插、换端口、多台无序列号读卡器、原生 PCI SD 卡或 USB/IP 驱动安装实测；对应纯分类测试不能代替这些硬件验收。
- 此实现信任 Windows 总线驱动及硬件报告，没有对抗恶意固件/恶意内核的硬件认证能力。重复 serial/container 会保守合并，而不会因此增加副本数。[Container conflicts](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/avoiding-device-container-conflicts)。
- 对一个底层介质经多个独立桥、不同 transport 或特殊多路径固件暴露的情况，标准共同 ContainerId、底层 ATA/NVMe ID、VPD 别名可帮助上层合并；如果硬件不暴露共同证据，PnP 只能证明可见的 USB 实体，不能发现所有隐藏的共享介质/供电/RAID 依赖。本实现不承诺任意拓扑的故障域完全独立。

显式只读诊断命令（会打印设备标识，不在常规测试中运行）：

```powershell
cargo test -p koalacopy-vfs pnp_identity::tests::probe_live_disk_pnp -- --ignored --nocapture
```
