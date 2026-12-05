# 项目工作约定

- 每次完成应用代码、样式或资源改动后，都要编译最新的 Windows 可执行文件，不能只验证前端构建。
- 使用 `pnpm --filter koalacopy-app tauri build --no-bundle` 构建 Release 可执行文件。
- 构建成功后确认生成的文件，并在回复中提供最新可执行文件的绝对路径链接。默认路径为 `target/release/koalacopy-app-tauri.exe`。
- 如果构建失败，说明具体原因；不要把旧产物当作本次最新版本交付。
