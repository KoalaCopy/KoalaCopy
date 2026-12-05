# 考拉拷卡 KoalaCopy 系统架构设计文档 (System Architecture Design)

| 文档属性 | 内容 |
| :--- | :--- |
| **项目名称** | **考拉拷卡 KoalaCopy** |
| **技术栈** | **Rust** (Core Engine & CLI) + **Tauri v2** (Desktop & Mobile Shell) + **TypeScript / React** (WebUI) |
| **目标平台** | Windows 10/11 · macOS 12+ · Linux (Ubuntu/Fedora/Arch) · iOS/iPadOS 16+ · Android 10+ (API 29+) |
| **文档版本** | v1.0 |

---

## 1. 架构设计原则

1. **核心引擎与壳层彻底解耦（Core-First Architecture）**：所有文件遍历、多路扇出 I/O、哈希计算、缓存绕过、ASC MHL 生成、报告渲染和断点续传逻辑，全部收敛在纯 Rust 核心库（`koalacopy-core` 等 Crates）中，**零 Tauri 依赖**。Tauri v2 仅作为跨五端的 GUI 容器与系统原生能力桥接层；同一套核心可直接编译出无头 `koalacopy-cli`。
2. **内存有界与零拷贝扇出（Bounded Memory & Zero-Copy Fan-Out）**：无论拷贝 10GB 还是 8TB 素材，内存占用严格受限于预分配的对齐缓冲池（Aligned Buffer Pool），单次读取源卡数据通过引用计数共享给多个目标写入线程。
3. **物理真实性优先（Physical Truth Over Speed Illusion）**：不追求虚假的“内存缓存写入速度”，严格执行 `fsync` 物理落盘与跨平台绕过操作系统 Page Cache 的物理读回校验。
4. **移动端原生文件描述符直通（Native FD Handoff）**：在 Android/iOS 上绝不通过高频跨语言字节数组拷贝（JS ↔ Kotlin/Swift ↔ Rust）传输媒体流，而是由原生层获取系统授权后将底层文件描述符（Raw FD）或安全作用域路径直接移交 Rust 引擎高速读写。

---

## 2. 系统分层全景架构

```mermaid
flowchart TB
    subgraph UI["表现层 Presentation Layer (Webview / CLI)"]
        WebUI["Tauri v2 WebUI<br/>(React + TypeScript + Tailwind + Zustand)"]
        CLI["koalacopy-cli<br/>(Clap 命令行终端 / JSON 输出)"]
    end

    subgraph Bridge["应用桥接层 Tauri v2 Bridge & Native Plugins"]
        Commands["Tauri Commands<br/>(任务控制 · 预设管理 · 设备查询)"]
        Telemetry["Tauri IPC Channel<br/>(10Hz 聚合进度与带宽遥测流)"]
        MobilePlugin["tauri-plugin-koalacopy-host (Kotlin / Swift)<br/>Android SAF FD Detach · iOS Security-Scoped URL<br/>ForegroundService / WakeLock / 防休眠"]
    end

    subgraph Core["纯 Rust 核心领域层 Core Domain Workspace"]
        Scheduler["任务调度器 & 状态机 (Job Manager)<br/>并发控制 · 断点恢复 · 重试策略"]
        Pipeline["1-Read N-Write 扇出引擎 (Copy Pipeline)<br/>对齐内存池 · 快慢盘滑动窗口 · MultiHasher"]
        MHL["ASC MHL 引擎 (koalacopy-mhl)<br/>ascmhl_chain.xml · 代际追加 · 复验"]
        Report["报告与通知引擎 (koalacopy-report / notify)<br/>HTML/PDF/CSV 生成 · Webhook / SMTP"]
        Store["嵌入式状态库 (SQLite)<br/>任务快照 · 文件级 Checkpoint · 预设配置"]
    end

    subgraph VFS["跨平台存储与系统抽象层 Storage & OS HAL (koalacopy-vfs)"]
        LocalFS["Desktop / iOS POSIX & Win32 Backend<br/>F_NOCACHE / FILE_FLAG_NO_BUFFERING / fadvise"]
        AndroidFS["Android SAF FD Backend<br/>DocumentsContract 元数据 + RawFd 流读写"]
        RemoteFS["Network Backend (P2: OpenDAL)<br/>SMB / WebDAV / S3 / OSS"]
    end

    WebUI <-->|"Invoke / Channel"| Commands
    WebUI <-- "TelemetryBatch" --- Telemetry
    Commands --> Scheduler
    CLI --> Scheduler
    MobilePlugin <--> Scheduler
    MobilePlugin --> AndroidFS
    MobilePlugin --> LocalFS

    Scheduler --> Pipeline
    Scheduler --> MHL
    Scheduler --> Report
    Scheduler <--> Store
    Pipeline --> LocalFS
    Pipeline --> AndroidFS
    Pipeline --> RemoteFS
```

---

## 3. Monorepo 与 Cargo Workspace 目录结构

采用单一代码仓库（Monorepo）组织 Rust 核心库、CLI、Tauri 原生插件与前端工程，最大化代码复用与类型同步（通过 `specta` / `tauri-specta` 自动从 Rust 结构体生成 TypeScript 类型定义）：

```text
koalacopy/
├── Cargo.toml                      # Cargo Workspace 根配置
├── package.json                    # 前端 pnpm workspace 配置
├── docs/                           # PRD、架构设计与竞品分析文档
├── crates/
│   ├── koalacopy-vfs/                 # 跨五端存储抽象层 (本地FS / Android FD / 页缓存绕过 / 磁盘容量检测)
│   ├── koalacopy-hash/                # 流式多哈希计算封装 (XXH3 / XXH64 / XXH128 / MD5 / SHA256)
│   ├── koalacopy-mhl/                 # ASC MHL v2.0 与 Classic MHL 读写、链式追加与校验器
│   ├── koalacopy-core/                # 核心任务调度器、1-to-N 扇出流水线、命名模板解析、SQLite 状态持久化
│   ├── koalacopy-report/              # CSV / JSON / HTML / PDF 拷卡报告生成器
│   ├── koalacopy-notify/              # Webhook (飞书/钉钉/企微/Bark/Telegram) 与 SMTP 邮件通知模块
│   └── koalacopy-cli/                 # 跨平台无头命令行工具 (Linux 服务器 / 树莓派 / 脚本自动化)
├── plugins/
│   └── tauri-plugin-koalacopy-host/   # 自定义 Tauri v2 插件
│       ├── rust/                   # 插件 Rust 接口
│       ├── android/                # Kotlin: SAF 目录树操作、detachFd()、ForegroundService、WakeLock
│       └── ios/                    # Swift: UIDocumentPicker、SecurityScopedResource、IdleTimer、BackgroundTask
└── apps/
    └── koalacopy-desktop-mobile/      # 主应用
        ├── src/                    # 前端 UI (React + TypeScript + Tailwind CSS)
        │   ├── layouts/            # Desktop 三栏布局 vs Mobile 自适应卡片流布局
        │   ├── features/           # Sources / Queue / Destinations / Presets / Reports / FocusScreen
        │   └── stores/             # Zustand 状态仓库 (订阅 Tauri IPC Channel)
        └── src-tauri/              # Tauri v2 宿主入口 (胶水层，薄封装调用 koalacopy-core)
            ├── capabilities/       # desktop.json & mobile.json 最小权限配置
            └── tauri.conf.json
```

---

## 4. 核心子系统深度设计

### 4.1 1-Read, N-Write 多路扇出流水线（Copy & Hash Pipeline）

传统复制工具对 $N$ 个目标盘串行拷贝会读取源卡 $N$ 次；而简单的同步锁步多线程写入又会导致**最慢的一块机械硬盘拖慢所有高速 SSD**。`koalacopy-core` 采用 **“引用计数对齐块 + 有界滑动窗口通道”** 模型：

```mermaid
sequenceDiagram
    participant Src as 源存储卡 (Read-Only)
    participant Reader as Source Reader 线程
    participant Hasher as Source MultiHasher
    participant Pool as AlignedBufferPool (有界内存池)
    participant W1 as Writer Worker 1 (NVMe SSD)
    participant W2 as Writer Worker 2 (USB HDD)

    loop 按块流式读取 (Chunk = 1MB ~ 4MB, 4KB 扇区对齐)
        Reader->>Pool: 申请空闲对齐缓冲块 (若池满则自然背压等待)
        Reader->>Src: 顺序读取数据填充 Buffer
        Reader->>Hasher: 更新源端流式哈希 (如 XXH3 + MD5)
        Reader->>W1: 发送 Arc<Buffer> (Bounded Channel, cap=64)
        Reader->>W2: 发送 Arc<Buffer> (Bounded Channel, cap=64)
    end
    Note over W1,W2: 快盘 W1 迅速写完释放自身 Arc 引用；<br/>只要领先慢盘 W2 不超过窗口上限，快盘不被慢盘微卡顿阻塞；<br/>当两路均写完某块，Arc 计数归零自动归还 Pool！
    W1->>W1: 写满 .koalacopy.tmp -> 设置 mtime -> fsync -> 原子 rename
    W2->>W2: 写满 .koalacopy.tmp -> 设置 mtime -> fsync -> 原子 rename
    W1->>W1: Read-back Verifier (绕过 OS 缓存物理重读计算 Hash 比对源 Hash)
    W2->>W2: Read-back Verifier (绕过 OS 缓存物理重读计算 Hash 比对源 Hash)
```

#### 关键工程细节：
1. **4KB 页对齐缓冲池（`AlignedBufferPool`）**：所有内存块按 `4096` 字节内存地址对齐分配（满足 Windows `FILE_FLAG_NO_BUFFERING` 和 Linux `O_DIRECT` 的硬件 DMA 对齐要求）。
   * **桌面端默认池上限**：`256 MB`（例如 64 个 4MB 块）。
   * **移动端默认池上限**：`64 MB`（例如 64 个 1MB 块），确保在 iOS 严苛的单进程内存水位限制下绝不触发 Jetsam 强杀。
2. **小文件聚合与并发优化**：相机卡中除了几十 GB 的 `.MP4/.MOV/.MXF/.R3D` 视频大文件，往往还伴随大量几 KB 的 `.XML/.BIM/.THM` 元数据小文件。调度器将文件分为**大文件流（单文件多块流水线）**与**小文件批处理通道**，减少频繁创建任务的调度开销。
3. **原子临时文件机制**：目标端写入时统一命名为 `.koalacopy.<filename>.<short_job_id>.part`。只有当字节数完全一致、`sync_all()` 物理刷盘成功且设置好原始修改时间（`mtime`）后，才原子重命名为正式文件名。任何时刻断电都不会留下看似正常实则残缺的“幽灵文件”。

---

### 4.2 跨五端物理读回校验：如何真正绕过 OS Page Cache？

如果刚把 10GB 文件写进目标硬盘，紧接着直接用标准 `File::open` 读回来算哈希，操作系统会直接把内存页缓存（Page Cache）里的数据返回给你——哪怕此时硬盘数据线接触不良或闪存颗粒写入坏块，校验也会“假阳性通过”。

`koalacopy-vfs` 针对五大操作系统实现分级缓存绕过策略（含安全回退机制）：

| 操作系统 | 写入完成落盘保证 | 读回校验绕过缓存机制 | 边界情况与安全回退（Fallback） |
| :--- | :--- | :--- | :--- |
| **macOS & iOS** | `fcntl(fd, F_FULLFSYNC)`（强制穿透磁盘控制器缓存写入物理介质） | 打开目标文件后调用 `fcntl(fd, F_NOCACHE, 1)` | 无需特殊文件长度对齐，原生支持 APFS / exFAT / SMB，极其稳定。 |
| **Windows** | `FlushFileBuffers(handle)` | 使用 `CreateFileW` 传入 `FILE_FLAG_NO_BUFFERING \| FILE_FLAG_SEQUENTIAL_SCAN`，配合 4KB 对齐 `AlignedBuffer` 读取 | 文件末尾不足一个扇区的尾块需对齐读取后按实际文件长度截断计算 Hash；若某些特殊驱动/网络卷返回 `ERROR_INVALID_PARAMETER`，自动回退至普通流读取并在报告标注。 |
| **Linux & Android** | `fdatasync(fd)` / `fsync(fd)` + 父目录 `fsync` | 1. 写入 `fsync` 后立即调用 `posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED)` 驱逐刚写入的脏页缓存；<br>2. 读回校验打开时尝试 `O_DIRECT`（若文件系统如部分 FUSE exFAT 驱动拒绝 `EINVAL`，无缝回退至 `POSIX_FADV_DONTNEED` 分段驱逐读） | `fadvise` 对 Android 原生 SAF `detachFd()` 拿到的本地 USB OTG 块设备文件描述符同样有效，且无尾块对齐烦恼。 |

---

### 4.3 移动端深度适配架构（Tauri v2 Mobile Bridge）

移动端（尤其是 Android SAF 与 iOS 沙盒）是跨平台拷卡软件最大的工程深水区。我们通过自定义插件 **`tauri-plugin-koalacopy-host`** 彻底解决性能与保活问题：

#### 1. Android 端：SAF 目录树解析 + 原生 `RawFd` 直通
* **为什么不用默认 JS 文件读写？** Tauri 标准 `@tauri-apps/plugin-fs` 适合读写单个配置文件，面对相机卡成百上千个嵌套目录和上百 GB 大文件流，若通过 IPC/JNI 传字节块会严重阻塞并耗尽内存。
* **`koalacopy` 原生直通方案**：
  1. 用户点击选择源卡或目标 PSSD，Kotlin 调用 `Intent(ACTION_OPEN_DOCUMENT_TREE)` 获取持久化的树级 URI（`content://com.android.externalstorage.documents/tree/...`），并调用 `takePersistableUriPermission`。
  2. **元数据与建目录**：Rust 核心通过 Tauri Plugin Rust-to-Kotlin 桥接接口调用封装好的 `DocumentsContract` 批量查询目录树或创建目标子目录及 `.part` 文件 URI。
  3. **高速数据流直通**：对于每个待读写的媒体文件 URI，Kotlin 执行：
     ```kotlin
     val pfd = contentResolver.openFileDescriptor(fileUri, mode) // "r" 或 "rw"
     val rawFd: Int = pfd!!.detachFd() // 脱离 JVM 生命周期管控，移交底层整数 FD
     ```
  4. Rust 端通过 `unsafe { std::fs::File::from_raw_fd(rawFd) }` 直接接管！此后数 GB 的读取、多线程写入、`fsync`、`posix_fadvise` **100% 在纯 Rust Native 层以 C 语言级极限速度运行，零 JNI 拷贝开销**。

#### 2. iOS / iPadOS 端：Security-Scoped Resource 生命周期管理
1. Swift 插件调用 `UIDocumentPickerViewController(forOpeningContentTypes: [.folder])` 允许用户同时或分步选取 SD 卡卷与外接 PSSD 目录。
2. 任务开始前，Swift 插件对源和目标 URL 调用 `url.startAccessingSecurityScopedResource()`，生成会话句柄并将真实的 POSIX 挂载路径（`/private/var/mobile/...`）传递给 `koalacopy-core`。
3. Rust 引擎直接使用标准 POSIX I/O + `F_NOCACHE` / `F_FULLFSYNC` 高速执行流水线。
4. 任务全部结束、取消或异常退出时，Rust `Drop` 守卫通知 Swift 调用 `stopAccessingSecurityScopedResource()` 释放系统内核配额。

#### 3. 跨端电源与后台保活策略
* **桌面端（Win/macOS/Linux）**：集成 `keepawake` crate，在队列有活跃任务时自动申请系统 `Prevent Idle System Sleep` 与 `Prevent Disk Sleep` 锁，任务清空后立即释放。
* **Android 端**：任务启动时自动拉起 `ForegroundService`（声明 `foregroundServiceType="dataSync"`），获取 `PARTIAL_WAKE_LOCK` 保持 CPU 不降频休眠，并在系统通知栏实时更新总体进度与速率。
* **iOS 端**：
  * **首选前台专注模式**：调用 `UIApplication.shared.isIdleTimerDisabled = true` 防止自动锁屏，同时 WebUI 自动可切换至 **“OLED 纯黑极简省电锁屏遮罩”**（仅显示微弱跳动百分比与防误触滑动解锁条），大幅降低 iPad/iPhone 长时间拷卡的屏幕发热与耗电。
  * **切后台兜底**：监听 `willResignActiveNotification`，立即向系统申请 `beginBackgroundTask`，若后台剩余时间不足（`< 5s`），通知 Rust 调度器优雅暂停当前块并刷写 SQLite Checkpoint，发送本地推送提醒用户切回前台一键无缝续传。

---

### 4.4 状态机、断点续传与 SQLite 存储模型

每项拷卡任务（Job）与子文件项（FileItem）均持久化在本地应用数据目录的 SQLite 数据库（WAL 模式，高并发读写安全）中：

```mermaid
stateDiagram-v2
    [*] --> Pending: 加入队列
    Pending --> Prechecking: 容量/循环路径/权限检查
    Prechecking --> Copying: 预检通过
    Prechecking --> Failed: 空间不足或无权限
    Copying --> Verifying: 所有目标盘写入并 fsync 完成
    Copying --> Retrying: 写入 I/O 报错 (重试 <= 3)
    Verifying --> Completed: 所有目标盘物理读回 Hash 匹配源 Hash
    Verifying --> Retrying: 发现哈希不匹配! 删除损坏目标文件重传
    Retrying --> Copying: 重新拷贝该单文件
    Retrying --> Failed: 超过最大重试次数
    Copying --> Paused: 用户暂停 / 掉盘中断 / 移动端后台超时
    Verifying --> Paused: 用户暂停 / 掉盘中断
    Paused --> Prechecking: 重新挂载恢复执行 (跳过已 Completed 文件)
```

**核心数据表结构简述**：
* `jobs`：`id`, `preset_id`, `source_uri`, `source_label`, `status`, `hash_algorithms` (JSON), `verify_mode`, `total_bytes`, `total_files`, `created_at`, `started_at`, `finished_at`。
* `job_destinations`：`id`, `job_id`, `dest_uri`, `dest_label`, `resolved_root_path`, `mhl_enabled`, `status`。
* `job_files`：`id`, `job_id`, `rel_path`, `size_bytes`, `mtime`, `source_hashes` (JSON), `status` (`pending` / `copied` / `verified` / `failed`), `retry_count`, `error_msg`。
* `file_dest_states`：记录每个文件在每个具体目标盘上的写入与校验独立状态，确保“A 盘已成功、B 盘掉线重连后只补拷 B 盘”。
* `presets`：保存用户的目录命名模板（如 `{date}_{project}/{cam}_{roll}`）、默认哈希组合与通知配置。

---

### 4.5 ASC MHL 标准引擎（`koalacopy-mhl`）

严格遵循 **ASC MHL v2.0** 规范，使用纯 Rust 高性能流式 XML 库 `quick-xml` 实现（避免加载数万文件清单时 DOM 树撑爆内存）：

1. **全新生成模式**：在每个目标备份根目录创建 `ascmhl/` 目录，写入 `0001_<FolderName>_<YYYY-MM-DD_HHMMSSZ>.mhl`，登记所有媒体文件的相对路径、字节大小、修改时间、计算的哈希值（如 `<xxh3>...</xxh3>`、`<xxh64>...</xxh64>`）及目录结构哈希（Directory Hashes，用于检测文件缺失或多余文件混入），随后生成并计算自身哈希写入 `ascmhl_chain.xml`。
2. **跨端链式接力模式（Chain Continuation）**：当检测到源目录已存在 `ascmhl/ascmhl_chain.xml` 时：
   * 先解析最新代际清单作为基准哈希真值（Ground Truth）；
   * 在读取源盘拷贝至新目标盘的同时，验证源盘文件是否与源 MHL 记录一致（捕获旅途中间介质损坏）；
   * 在目标盘继承原 `ascmhl/` 历史文件，并追加 `0002_...mhl` 新代际记录，形成完整的司法级保管链（Chain of Custody）。

---

### 4.6 Tauri v2 前后端通信协议与性能优化

面对包含 5,000 个小文件的存储卡，若每拷完一个文件或每写 1MB 就触发一次全局事件，Webview 主线程会被序列化与重绘彻底卡死。架构上采用 **命令控制与遥测流分离**：

1. **低频控制指令（Commands）**：使用 `#[tauri::command]` + `tauri-specta` 强类型生成，处理 `create_job`, `pause_job`, `resume_job`, `cancel_job`, `list_volumes`, `verify_mhl_folder`, `export_report` 等请求。
2. **高频进度流（Throttled Telemetry Channel）**：
   * Rust 引擎内部使用无锁原子计数器（`AtomicU64`）实时累加 `bytes_read`、`bytes_written_per_dest[i]`、`bytes_verified_per_dest[i]`。
   * 独立的 **Telemetry Ticker 协程** 每 `100ms`（10 Hz）采样一次快照，通过滑动时间窗口（EWMA 指数移动平均）计算平滑传输速率与 ETA，打包成单个精简的 `TelemetrySnapshot` 结构体，经由 Tauri v2 高速 `tauri::ipc::Channel` 推送至前端 Zustand Store。
   * 前端仅做 10 FPS 轻量数值与进度条平滑插值渲染，CPU 占用率趋近于 0%。

---

## 5. 核心 Rust 依赖选型矩阵（Crate Matrix）

所有核心依赖均选用社区成熟、活跃维护且符合宽松开源许可（MIT / Apache-2.0）的纯 Rust 实现：

| 领域模块 | 推荐 Rust Crate | 选型理由 |
| :--- | :--- | :--- |
| **异步与并发运行时** | `tokio` + `crossbeam-channel` | `tokio` 负责任务编排、定时器与网络通知；磁盘重负载阻塞式对齐读写使用专用线程池 + `crossbeam` 有界通道，避免阻塞异步调度器 |
| **高速哈希计算** | `xxhash-rust` (开启 SIMD `xxh3` / `xxh64`)、`md-5`、`sha2` | 纯 Rust 实现，支持 AVX2 / NEON 硬件 SIMD 指令加速，无 C 交叉编译烦恼，五端一键编译 |
| **ASC MHL / XML** | `quick-xml` + `serde` | 极速流式 XML 读写，内存占用极低 |
| **状态持久化** | `rusqlite` (开启 `bundled` 特性) | 内嵌编译最新 SQLite 源码，在 Windows/Linux/Android/iOS 上无需依赖宿主系统参差不齐的动态库 |
| **磁盘与设备检测** | `sysinfo` + 平台原生 API (`DiskArbitration` / `udev` / Win32 Volume API) | 实时获取磁盘挂载列表、总容量、剩余可用空间与可移动设备属性 |
| **防休眠锁** | `keepawake` | 跨 Win/macOS/Linux 阻止系统与磁盘休眠 |
| **PDF / HTML 报告** | `askama` (HTML 模板) + `typst` 或轻量 `genpdf` / Webview 原生打印 | `askama` 编译期类型安全生成精美可独立浏览的单文件 HTML 报告；同时支持一键离线生成标准 PDF |
| **远程通知** | `reqwest` (开启 `rustls-tls`) + `lettre` | 纯 Rust TLS 栈（告别 OpenSSL 交叉编译噩梦），发送飞书/钉钉 Webhook 与 SMTP 邮件 |
| **类型安全 IPC** | `specta` + `tauri-specta` | 自动将 Rust 数据结构导出为前端 `.ts` 接口，前后端联调零手写类型错误 |
| **命令行界面** | `clap` + `indicatif` | 为 `koalacopy-cli` 提供现代化的参数解析与多路终端进度条展示 |

---

## 6. 质量保障与数据可靠性验证体系（Testing & Chaos Strategy）

拷卡软件的核心尊严是 **“绝不漏报任何一个比特的错误，绝不丢失任何一个文件”**。在 CI/CD（GitHub Actions 覆盖 Linux / macOS / Windows 及 Android/iOS 交叉编译检查）中必须内置以下自动化测试套件：

1. **比特翻转故障注入测试（Bit-Flip Chaos Test）**：
   * 在集成测试中使用自定义 Mock `VfsBackend`，模拟在写入目标盘第 $X$ 个文件的随机偏移量处悄悄翻转 `1 bit` 数据（文件大小与时间戳完全不变）。
   * **断言**：`koalacopy-core` 的读回校验器必须 100% 捕获哈希不匹配，自动触发单文件删除重传；若连续 3 次均注入故障，任务最终状态必须为 `Failed`，且绝不生成通过的 MHL 或点亮安全退卡绿灯。
2. **中途断电/掉盘恢复测试（Crash & Drop Recovery Test）**：
   * 模拟拷贝到 50% 时目标盘返回 `EIO / ENODEV` 错误并终止任务，遗留 `.koalacopy.*.part` 临时文件。
   * **断言**：重新恢复任务后，已完成校验的前 50% 文件被秒级跳过，临时残缺文件被清理并完整重拷后 50%，最终整盘生成的 ASC MHL 清单与一次性拷完完全一致。
3. **跨软件工业互操作测试（ASC MHL Interop Test）**：
   * 使用官方开源参考工具 `ascmhl` CLI（`ascmitc/mhl`）对 `koalacopy-mhl` 生成的备份目录执行 `ascmhl verify`，确保 XML 格式、路径斜杠规范（Windows 反斜杠转标准正斜杠）与哈希值 100% 通过官方标准校验器验证。

---

## 7. 下一步开发启动建议（Bootstrap Plan）

架构与需求已完备，建议按以下顺序动手初始化仓库并进入编码阶段：

1. **Step 1：初始化 Cargo Workspace 与 `koalacopy-hash` + `koalacopy-vfs` + `koalacopy-mhl`**：先跑通纯 Rust 的对齐缓冲池、1 对 N 扇出写入、跨平台绕过缓存读回校验及 ASC MHL 生成，通过全部单元测试与 Bit-Flip 注入测试。
2. **Step 2：构建 `koalacopy-core` 与 `koalacopy-cli`**：接入 SQLite 任务状态机、动态目录命名模板，先在命令行跑通真实 SD 卡到双 SSD 的极限测速。
3. **Step 3：搭建 Tauri v2 应用骨架与桌面端三栏暗色 UI**：接入 `tauri::ipc::Channel` 遥测流，实现拖拽源/目标、预设管理、HTML/PDF 报告导出与飞书/钉钉 Webhook 通知。
4. **Step 4：开发 `tauri-plugin-koalacopy-host` 移动端原生层**：攻克 Android SAF `detachFd()` 与 iOS Security-Scoped URL + 防息屏专注模式，完成五端大一统闭环。
