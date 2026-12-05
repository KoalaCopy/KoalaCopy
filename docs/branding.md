# 考拉拷卡 KoalaCopy 品牌约定

- 中文名称：考拉拷卡。
- 英文名称：KoalaCopy；面向用户的完整名称为“考拉拷卡 KoalaCopy”。
- 源码包、CLI、环境变量和目录分别使用 `koalacopy` / `koalacopy-*` / `KOALACOPY_*`。
- 应用标识为 `com.koalacopy.offload`。

## 图标

采用黑色背景、月光银渐变的考拉头像，保留耳朵、眼睛和长鼻子的剪影。

- Apple 方形原稿：`apps/koalacopy-app/src-tauri/icons/icon-1024-square.png`，1024×1024。
- 圆角母版：`apps/koalacopy-app/src-tauri/icons/icon-1024-rounded.png`，使用 Apple 官方图标模板轮廓。
- Windows 图标：同目录 `icon.ico`，包含 16、24、32、48、64、256 像素图像。
- 原生多平台资源：同目录 PNG、ICNS、`ios/` 和 `android/`。
- 前端标题栏和网站图标：`apps/koalacopy-app/public/logo.png`、`favicon.png`。

Apple 方形原稿不预裁圆角；系统在显示时处理最终形状。圆角版用于 Windows 和预览。

## 命名与构建

本项目处于开发阶段，品牌与内部命名直接切换为 KoalaCopy。配置、状态库、WebView 偏好、运行锁、临时文件和报告目录统一使用新名称，不保留旧品牌名称兼容或自动迁移逻辑。

```powershell
pnpm --filter koalacopy-app tauri build --no-bundle
```

最新可执行文件为 `target/release/koalacopy-app-tauri.exe`。GNU/LLVM Windows 构建需要同目录的 `WebView2Loader.dll`。
