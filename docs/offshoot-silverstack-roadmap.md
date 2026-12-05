# KoalaCopy 与 OffShoot 和 Silverstack 功能对比及迭代建议

核对日期：2026 年 12 月 5 日。当前功能以本工作区源码和已有测试为准；竞品按官方功能页与版本说明区分产品，不把 PRD 中的目标视为已经交付的能力。

**建议定位：面向摄影师、小型制作团队和数据管理员，提供可靠、易用、可追溯的中文拷卡工作流。** 近期以 OffShoot 和 Pomfort Offload Manager 的日常拷卡体验为参照，吸收 Silverstack 的逐副本状态、项目历史与交接报告。完整调色、专业 RAW 播放和 dailies 制作放到远期。

KoalaCopy 已具备多目标拷贝、流式多哈希、目标读回、命名模板、基础报告、CLI 和 Webhook。当前最重要的提升空间是**安全状态的可信度、任务恢复、行业互操作和交接流程**。移动端与原生云存储适合在这些基础稳定后分别验收。

## 竞品定位和版本边界

| 产品 | 主要解决什么问题 | 对 KoalaCopy 的参考价值 |
| --- | --- | --- |
| OffShoot Standard | 日常多源多目标拷卡、校验、重复文件处理、队列与停止恢复、命名预设、日志、报告、单目标级联备份 | 直接参照其低操作负担和传输管理 |
| OffShoot Pro | 增加 ASC MHL、S3 目标、API/脚本、高级预设、Ingest Browser、多级联组及专用摄影机工作流 | 参考专业交付、自动化与云端扩展 |
| OffShoot Solo | iPhone/iPad 上的轻量拷卡；一源、最多两目标，目标逐个传输 | 参考移动场景，不能直接套用桌面版能力 |
| Pomfort Offload Manager | 校验拷卡、项目/拍摄日历史库、PDF/HTML/CSV 交接报告 | 与 KoalaCopy 近期方向非常接近，值得一起对标 |
| Silverstack XT | 素材库、元数据、副本位置管理、播放/QC、专业交接及可重复工作流；具备基础转码 | 借鉴素材与副本台账，逐步补齐轻量媒体管理 |
| Silverstack Lab | 在 XT 基础上扩展完整 dailies 管线，包括自动音画同步、多转码预设与代理交付 | 远期参考，开发与格式维护成本高 |

依据：[OffShoot 版本表](https://docs.hedge.video/offshoot/standard-vs.-pro)、[Solo 官方说明](https://docs.hedge.video/offshoot/solo)、[Offload Manager 功能](https://pomfort.com/offloadmanager/features/)、[Silverstack XT 功能](https://pomfort.com/silverstackxt/features/)、[XT/Lab 9.0 功能边界调整](https://kb.pomfort.com/silverstack/hands-on/troubleshooting/changes-in-silverstack-xt-and-silverstack-lab-with-version-9/)。

已有竞品文档中，以下信息需要更新：

- **Silverstack XT/Lab 和 Offload Manager 是 macOS 产品。** Pomfort 的 MediaVerify 支持 Windows，不能将其平台能力计入 Silverstack。[系统要求](https://kb.pomfort.com/licensemanagement/license-management/system-requirements/)
- **OffShoot 已有原生 PDF/HTML 报告。** 2026 年 5 月发布的 Reports 能汇总多次传输，并附带缩略图和媒体元数据；FoolCat 仍侧重更深入的相机报告。因此“OffShoot 只有日志，视觉报告必须另购”已过时。[Reports 发布说明](https://hedge.co/blog/offshoot-reports)
- **普通 MHL 和 ASC MHL 应分开。** OffShoot Standard 支持普通 MHL，ASC MHL 属于 Pro。[版本表](https://docs.hedge.video/offshoot/standard-vs.-pro)
- **XT 并非完全没有转码或调色。** Lab 的主要增量是完整 dailies 工作流，不能把所有 LUT、RAW 调整、播放 QC 一概归为 Lab 专有。[版本边界](https://kb.pomfort.com/silverstack/hands-on/troubleshooting/changes-in-silverstack-xt-and-silverstack-lab-with-version-9/)

## 功能对比

“已实现”表示存在真实代码和调用链；“部分”表示能力有边界或工作流尚未闭合，不代表已经通过全部平台和设备验收。

| 能力 | OffShoot | Silverstack 系列 | KoalaCopy 当前状态 |
| --- | --- | --- | --- |
| 多目标校验拷贝 | 支持，多源任务与队列模式 | Offload Manager/XT/Lab 支持 | **已实现**单源一读多写；GUI 多源按任务串行 |
| 校验层级 | Transfer、Source、Source & Destination | 目标校验，可追加源校验 | **已实现**完整目标读回、流式、仅复制三种模式 |
| 哈希算法 | XXH64BE，另有 MD5/SHA1/C4 | 支持 xxHash 系列等多种算法 | **已实现**XXH3、XXH64、XXH128、MD5、SHA256 |
| 停止与恢复 | 文件级停止恢复；不续传半个文件 | 支持任务恢复 | **部分**：取消、强制复验重试、文件 checkpoint；缺少重启恢复队列 |
| 暂停 | 支持停止后恢复 | 可取消和恢复任务 | **部分**：当前“暂停排队”不暂停正在执行的任务 |
| 快盘到慢盘级联 | 标准版单级联目标；Pro 多组和多级 | XT/Lab 有级联与按卷调度 | **未实现**；有界缓冲只能吸收短暂速度差 |
| 同名冲突 | 重复检测与冲突改名 | 重复素材识别和相关工作流 | **部分**：全部目标文件存在时有哈希比较；部分目标已有文件时的冲突保护待完善 |
| 目录与预设 | 标签、变量、过滤、组织和预设 | 项目、卡卷、路径模板、工作流预设 | **部分**：动态模板与预设已保存，目标组合和项目上下文未完整纳入 |
| 插卡与退卡 | 磁盘工作流与相关集成 | 自动识卡、卸载 | **部分**：启动自动发现；缺持续热插拔流程和安全弹出入口 |
| MHL 与独立复验 | MHL；Pro ASC MHL；独立复验 | MHL/ASC MHL 工作流 | **部分**：生成、追加、最新代复验已实现；全历史验证和外部互操作待验收，GUI 无复验入口 |
| 副本状态与素材历史 | 传输日志及汇总报告 | 素材库记录副本位置与校验状态 | **部分**：有任务安全提示和 SQLite 记录，缺卡级/物理盘级台账与历史页面 |
| 交接报告 | PDF/HTML，支持多任务汇总及缩略图 | 专业报告与媒体信息 | **部分**：HTML/CSV、JSON 接口/CLI；缺内置 PDF、缩略图、时间码和跨任务汇总 |
| 素材检索与 QC | 以传输/整理为主 | XT/Lab 有素材库、播放与 QC | **未实现**媒体库、播放器、QC、LUT/CDL 管理 |
| 代理和 dailies | 可集成 EditReady 等独立产品 | XT 基础转码；Lab 完整 dailies | **未实现** |
| NAS 与云 | Pro 原生 S3 目标 | XT/Lab S3 上传；LTFS 和 ShotHub 是不同能力 | **部分**：能处理系统已挂载的路径并识别云盘品牌，无原生对象存储上传和远端完成确认 |
| 自动化与通知 | Connect；Pro API/脚本 | XT/Lab Lua 工作流扩展、生态集成 | **已实现基础**：CLI、Webhook；缺通知送达状态与失败重试 |
| 平台 | Windows/macOS；Solo 为 iOS/iPadOS | XT/Lab/Offload Manager 为 macOS | **分层推进中**：桌面条件代码和 Windows 构建存在；移动桥接尚未接成完整传输链路 |

校验比较必须使用相同条件：OffShoot 的默认 Transfer 模式对源和目标比较文件大小，并不等于 Source & Destination 的完整读回。KoalaCopy 的 FullReadback 是源读取流哈希与目标读回哈希比较，也不等于独立再读一次源卡。不能用不同模式的耗时得出谁更快的结论。[OffShoot 校验说明](https://docs.hedge.video/offshoot/features/verification)

OffShoot 恢复也是文件级恢复，不支持续传已经复制了一部分的大文件；块级续传不必成为 KoalaCopy 近期对标的前提。[停止与恢复](https://docs.hedge.video/offshoot/features/stop-and-resume)

级联的价值是先完成快盘备份，再从快盘向慢盘复制，尽早释放源卡读取资源。它不自动意味着已经满足格式化源卡所需的副本数量。[OffShoot 级联](https://hedge.co/blog/cascading)、[Silverstack 调度](https://kb.pomfort.com/silverstack/hands-on/configuring-workflows/optimizing-the-workflow-and-job-performance/)

云与自动化需保留边界：OffShoot 的 S3 当前是目标；ShotHub 主要同步库信息、元数据与 look；Silverstack Lua 是应用内的工作流扩展，不能据此无头启动或执行工作流。KoalaCopy 的 CLI 有独立价值。[S3 目标](https://docs.hedge.video/offshoot/features/s3-transfers)、[ShotHub](https://pomfort.com/shothub/)、[Silverstack 脚本接口](https://github.com/pomfort/silverstack-scripting)

## 当前最值得优先修补的差距

### 安全格式化依据

当前完成判定使用完整读回模式与目标路径数量。两个目录可能属于同一块物理盘；自动发现的 DCIM 或 PRIVATE 目录也可能只覆盖一张卡的一部分。界面应先说明“本次所选范围已验证”，只有卡级素材范围、要求的独立副本和验证状态均满足规则，才允许出现可格式化提示。

建议建立 `卡 → 素材范围 → 文件 → 目标副本 → 校验记录` 的关系，区分复制完成、校验通过、沿用旧记录、校验降级和副本不足。设备身份不能仅靠盘符或目录判断；设备独立性无法确认时显示“未知”。这是 Silverstack 的副本状态管理最值得借鉴的部分。[Silverstack 校验状态](https://kb.pomfort.com/silverstack/reference/library/verification-states/)

代码依据：[安全判定](../crates/koalacopy-core/src/engine.rs#L830)、[GUI 副本阈值](../apps/koalacopy-app/src/App.tsx#L446)。

### 恢复与报告语义

普通 checkpoint 命中只核对源大小/修改时间以及目标文件是否存在，就可能复用以前的成功记录；目标此后发生变化时，这不构成本次完整性证明。应记录验证时间与策略，恢复时识别设备和文件变化，对缺少可靠证据的副本重新校验。

当前 GUI 的显式“重试”已经设置强制复验，问题主要在普通恢复、重新提交及 CLI 默认路径。另需修正目标摘要固定写入 `VERIFIED` 的行为，让仅复制模式的报告准确显示未校验。

代码依据：[checkpoint 路径](../crates/koalacopy-core/src/engine.rs#L428)、[显式重试](../apps/koalacopy-app/src/lib/transferQueue.ts#L531)、[目标报告状态](../crates/koalacopy-core/src/engine.rs#L826)。

### MHL 互操作和历史完整性

现有测试证明本项目生成的清单能由本项目读取和验证；当前复验重点是最新一代。应补齐历史代际、空哈希、缺失记录、无共同算法及异常路径的严格处理，再通过官方 XSD、参考实现和竞品样本做双向互操作验收。完成之前，“ASC MHL 实现已存在”比“无缝兼容所有行业软件”更准确。[ASC 官方参考实现](https://github.com/ascmitc/mhl)

代码依据：[最新代读取与验证](../crates/koalacopy-mhl/src/lib.rs#L183)、[上游清单比对](../crates/koalacopy-core/src/engine.rs#L741)。本次没有执行外部 schema/竞品互操作验证，不能据此宣布完全合规或完全不合规。

### 按目标隔离失败

当前文件重试会涉及该文件的全部目标。建议改为逐目标持久化状态：一个目标失败时保留其他目标的成功证据，恢复后只补失败副本，失败任务也能导出明确的异常清单。该状态模型同时为后续级联、云上传和交接报告打基础。

代码依据：[重试处理](../crates/koalacopy-core/src/engine.rs#L626)。

同名冲突也需逐目标处理：当前只有所有目标文件都存在时才进行哈希比较。如果一个目标缺文件，另一个目标已有同名、同尺寸但不同内容的文件，已有文件可能跳过哈希冲突检查而进入写入替换流程。应将此场景加入 P0 验收，确保默认策略保留冲突文件并明确报告。[冲突判断](../crates/koalacopy-core/src/engine.rs#L1029)

### 已有接口的产品入口

历史报告查询和独立 MHL 复验已有前后端接口，但当前界面没有入口。这是投入相对较小、用户容易感知的一批改进。相比继续增加哈希算法，更值得先让用户能回答“昨天哪张卡在哪块盘上”“这份交付现在还能否通过验证”。

代码依据：[复验与历史接口](../apps/koalacopy-app/src/lib/api.ts#L201)。

## 分阶段迭代建议

以下版本名为规划建议，不是发布日期承诺。投入等级是相对复杂度，具体排期应在设备和测试范围确定后估算。

| 阶段 | 交付目标 | 主要功能 | 投入与依赖 | 验收标准 |
| --- | --- | --- | --- | --- |
| P0 可靠性版本 | 每个成功状态都有证据 | 修正恢复与报告状态；卡级/物理设备级副本判定；逐目标失败与冲突处理；持久化任务；MHL 严格验证与互操作 | 中至大；后续阶段的前置条件 | 重启、目标掉线、同盘双目录、部分目录、篡改文件、校验回退均不能产生错误安全提示；部分目标缺文件时仍保护其他目标的同名冲突文件；有持久化失败原因 |
| P1 日常工作流版本 | 多卡工作连续且可恢复 | 历史与复验页面；完整预设管理；热插拔发现；安全弹出；清晰的暂停/继续；通知结果与重试 | 中；历史与复验入口可先做 | 重启找回队列与配置；完成任务可查找报告；重复插卡不误建重复任务；通知失败可见 |
| P2 专业交接版本 | 收工可直接交付 | PDF/HTML 汇总；元数据与缩略图；项目/拍摄日/卡卷索引；副本位置查询；级联备份与按盘调度 | 中至大；依赖副本状态和持久化任务 | 同一天多卡汇总无遗漏；报告标明副本、校验方式和异常；元数据提取失败不影响原始素材备份 |
| P3 平台与扩展版本 | 开放流程和跨设备使用 | 分平台发布验收；移动端授权/保活/恢复；原生 S3；外部工具钩子；可选代理转码 | 大；移动、云、转码分别立项 | 每项通过独立真机/协议测试；云远端完成与本地同步状态分开；代理失败不改变原始备份结论 |

P0 的恢复能力优先做到文件级可靠恢复；大文件块级续传、复杂并发和完整媒体制作工具随后评估。P2 的元数据提取及缩略图优先从已验证目标读取，避免额外占用源卡，并与备份主任务隔离。

### 下一轮可以直接拆分的任务

| 顺序 | 任务 | 完成条件 |
| --- | --- | --- |
| 1 | 统一校验状态与报告状态 | 仅复制不再显示 VERIFIED；旧记录与本次复验可区分；缓存策略回退有明确状态 |
| 2 | 修正安全副本与素材范围模型 | 同盘两目录不能充当两份独立备份；子目录完成不能自动代表整卡可格式化；来源和目标身份可追踪 |
| 3 | 持久化每目标任务与恢复 | 杀进程后找回原配置和进度；源或目标发生变化时重新检查；健康副本不重复覆盖 |
| 4 | MHL 互操作测试集 | 官方参考工具与 KoalaCopy 双向读取；竞品样本复验；历史清单缺失/损坏、空哈希和算法不一致有确定结果 |
| 5 | 上线历史和独立复验入口 | 能按时间/项目/源查询报告，选择目录复验，得到明确缺失与损坏清单 |
| 6 | 补全预设与交接报告 | 预设包含目标角色和项目上下文；先提供日汇总，再加入 PDF、媒体元数据和缩略图 |

建议监测五类结果：故障测试中的错误安全提示数、重启后任务恢复成功率、MHL 双向互操作通过率、每张卡完成交接的人工操作次数、同一硬件和校验模式下的总耗时及源卡占用时间。未完成同条件实测前，不宣称速度优于竞品。

## 差异化方向与暂缓范围

**近期差异化**可以来自中文工作流、透明的验证证据、开放 CLI、国内 Webhook 和简洁交接。已有功能应优先变得可靠、可发现、可复用。Windows 的成熟体验可以作为当前交付重点，Linux 与移动端在各自验收后成为新增优势。

**移动端仍是候选增长方向。** 现有 Android/iOS 原生文件含授权与电源管理代码，但 Rust 注册、前端调用与文件访问链路尚未接通。应分别验证外接存储授权、持续大文件传输、前后台切换、断连恢复和跨端 MHL 接力，再宣称五端可用。[移动插件入口](../plugins/tauri-plugin-koalacopy-host/src/lib.rs#L46)

**原生云端备份需要独立完成证明。** 当前识别系统挂载云盘，并不能证明供应商已上传完成；后续增加 S3 时，应实现可重试上传、远端校验策略和独立状态。[云卷识别实现](../crates/koalacopy-vfs/src/cloud_volume.rs#L1)

暂缓完整 RAW 解码、调色台、自动音画同步、专业 dailies 管线、LTO 磁带库管理及团队协作服务。优先用外部工具连接代理转码和后期流程，核心产品专注素材备份与交接。

README/PRD 中“零比特误差”“物理真校验”“五端统一”“无缝兼容”等描述也应在后续文档维护中改为有条件、可验收的表达。OS 缓存绕过策略存在平台差异和回退，Linux 的 fadvise 是建议性驱逐；它们都不能保证应用控制全部硬件或远端缓存。[读回实现](../crates/koalacopy-vfs/src/uncached_io.rs#L143)

## 本次验证范围

- 核心、MHL、VFS、哈希现有单元测试：`cargo test -p koalacopy-core -p koalacopy-mhl -p koalacopy-vfs -p koalacopy-hash --lib --offline`，39 项通过。
- 前端现有队列、路径和启动发现测试：`transferQueue.test.cjs`、`storagePath.test.cjs`、`startupCameraDiscovery.test.cjs`，29 项通过。
- 覆盖已有比特翻转重试、永久损坏失败、显式强制复验、流水线、多代自有清单往返等行为；没有执行竞品性能横评、外部 MHL 互操作、硬件掉电/拔盘或移动端真机验收。
- 本次只新增分析文档，未修改业务实现。测试通过说明已有用例符合当前行为，不替代上述新增验收要求。
