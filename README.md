# 考拉拷卡 KoalaCopy

> **开源、全平台（Windows · macOS · Linux · iOS · Android）专业级影视与摄影素材备份校验软件**

**考拉拷卡 KoalaCopy** 基于 **Rust + Tauri v2** 构建，旨在为影视 DIT、商业摄影师、视频创作者与极客团队提供**零比特误差**的多目标并行拷卡（Offload）、绕过系统缓存的物理读回校验、**ASC MHL v2.0** 工业标准清单以及移动-桌面跨端接力工作流。

应用采用月光银渐变考拉头像。源码包、命令、配置和数据目录统一使用 `koalacopy` 名称。项目处于开发阶段，直接切换到新命名，不包含旧品牌兼容或迁移逻辑。Windows Release 可执行文件构建命令：

```powershell
pnpm --filter koalacopy-app tauri build --no-bundle
```

构建输出：`target/release/koalacopy-app-tauri.exe`。

## 核心特性

- **1-Read, N-Write 零拷贝扇出引擎**：单次读取源存储卡，通过 4KB 扇区对齐内存池（`AlignedBufferPool`）与滑动窗口通道并发写入多个目标盘，快盘不被慢盘微卡顿拖累。
- **绕过 OS 缓存的物理真校验**：
  - **macOS / iOS**：`F_FULLFSYNC` + `fcntl(F_NOCACHE)`
  - **Windows**：`FlushFileBuffers` + `FILE_FLAG_NO_BUFFERING`（带特殊卷自动回退）
  - **Linux / Android**：`fdatasync` + `POSIX_FADV_DONTNEED`
- **多哈希算法并行计算**：单遍流式支持 `XXH3`（默认极速）、`XXH64`、`XXH128`、`MD5`、`SHA-256`。
- **ASC MHL v2.0 工业标准兼容**：自动生成 `ascmhl/` 保管链（`ascmhl_chain.xml` + 代际 `.mhl`），支持户外手机/平板一备、室内电脑接力复验并追加代际。
- **防呆与无人值守**：相机卡结构自动识别（Sony / Canon / ARRI / RED / BMD / DJI / Insta360）、动态目录命名模板、HTML/CSV/JSON 交接报告、飞书/钉钉/企微/Bark Webhook 远程通知，以及 **SAFE TO FORMAT（安全退卡绿灯）** 指示器。
- **五端统一 + 无头 CLI**：一套 Rust 核心同时驱动桌面三端、iOS/Android（原生 SAF `detachFd` 直通与 OLED 防息屏专注模式）及 `koalacopy-cli`。
- **启动自动添加相机素材源**：桌面端启动后检查已挂载磁盘，将 `DCIM`、Sony `M4ROOT` / `PRIVATE` 等常见相机素材目录自动加入源区，保留完整视频目录及伴生文件。支持被读卡器报告为固定磁盘的卡，跳过系统盘、云盘及空素材目录；同卡的照片和视频目录分别列出。扫描不会开始传输，手动选择保持优先，移除的源不会因普通磁盘刷新重新出现。未识别的目录仍可手动添加。
- **磁盘与目录区分**：卷根目录使用银灰斜视磁盘图标（深色前面板、绿色指示灯），具体目录使用黄色文件夹图标。源区、目标区和拖动预览保持一致；不再提供图标样式选择。

## 文档导航

- [品牌名称与图标约定](docs/branding.md)
- [竞品分析报告](docs/competitive-analysis.md)
- [产品需求文档 (PRD)](docs/prd.md)
- [系统架构设计文档](docs/architecture.md)

## 仓库目录结构

```text
koalacopy/
├── crates/
│   ├── koalacopy-hash/                # 流式多哈希计算模块 (XXH3/XXH64/XXH128/MD5/SHA256)
│   ├── koalacopy-vfs/                 # 4KB 对齐内存池、跨平台缓存绕过与存储抽象层
│   ├── koalacopy-mhl/                 # ASC MHL v2.0 账本生成、链式追加与校验器
│   ├── koalacopy-report/              # HTML / CSV / JSON 交接报告导出
│   ├── koalacopy-notify/              # 飞书 / 钉钉 / 企微 / Bark / 通用 Webhook 通知
│   ├── koalacopy-core/                # 1-to-N 扇出调度器、断点续传、SQLite 状态库与混沌测试钩子
│   └── koalacopy-cli/                 # 无头命令行工具
├── plugins/
│   └── tauri-plugin-koalacopy-host/   # Android SAF RawFd 直通与 iOS 安全作用域/防休眠原生插件
└── apps/
    └── koalacopy-app/                 # Tauri v2 + React + TypeScript + Tailwind 片场暗色应用
```

## 快速开始

### 1. 环境依赖准备

确保本机已安装 **Rust (1.80+)** 与 **Node.js (20+) + pnpm**：

```powershell
# Windows (使用 winget 一键安装依赖)
winget install Rustlang.Rustup OpenJS.NodeJS.LTS Microsoft.VisualStudio.2022.BuildTools
npm install -g pnpm
```

### 2. 运行核心引擎测试与 CLI

```bash
# 运行包含比特翻转故障注入 (Bit-Flip Chaos Test) 在内的全套单元测试
cargo test

# 使用 CLI 执行 1 对 2 并行校验拷卡并生成 ASC MHL 与 HTML 报告
cargo run -p koalacopy-cli -- offload \
  --src "/Volumes/SONY_A001" \
  --dst "/Volumes/Backup_SSD_A" \
  --dst "/Volumes/Backup_HDD_B" \
  --hash xxh3,md5 \
  --template "{date}_{project}/{cam}_{roll}" \
  --project "Commercial_Shoot" --cam "CamA" --roll "A001" \
  --mhl --report-html
```

### 3. 启动桌面端与移动端 GUI

```bash
pnpm install

# 启动桌面端开发模式
pnpm dev

# 启动移动端开发模式 (需配置 Android Studio / Xcode)
pnpm android:dev
pnpm ios:dev
```
