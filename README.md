# everything_rs (`rs-search`)

纯 Rust 实现的 Windows 本地极速文件搜索工具：后端通过只读 NTFS MFT/USN 日志建立全盘索引并提供本机命名管道服务，前端采用普通权限（`asInvoker`）`egui` 桌面客户端。

## 目录结构

| 目录 | 说明 |
| --- | --- |
| `core/` | 后端 Cargo Workspace：`rs-protocol`、`rs-index-core`（含 `memchr::memmem` 加速）、`rs-service`（只读 NTFS/USN、RSDB v2 校验落盘、SCM 系统服务）、`rs-sdk`、`rs-cli`。详见 [core/README.md](core/README.md)。 |
| `ui/` | 桌面端单文件多入口 GUI（`egui/eframe`）：即时防抖搜索、`path:` 模糊路径匹配、内置 QuickLook（JSON/Markdown 高亮与预览内 `Ctrl+F`）、并发 MD5 查重清理、系统托盘与全局热键（默认 `Ctrl+Shift+Space`）。 |

## 安全设计

- **权限隔离**：GUI 始终以普通用户权限运行；仅在需要启动/安装只读索引服务时，通过 Win32 原生 `ShellExecuteExW("runas")` 拉起自身子命令。
- **默认只读保护**：`SAFE_READONLY_MODE` 每次启动默认开启，防止误删/误改；如需执行重命名、粘贴或移至回收站，点击左下角 **「只读保护 (点击解锁)」** 即可临时解锁（重启自动恢复只读）。
- **原子持久化**：索引缓存 `.db` 采用 RSDB v2 格式（IEEE CRC32 校验 + `File::sync_all()` + Win32 `MoveFileExW` 原子替换），损坏时自动告警并回退全量扫描。

## 构建与运行（Windows / Rust ≥ 1.88）

```powershell
# 1. 检查与测试后端
Push-Location core
cargo clippy --workspace --all-targets
cargo test --workspace
Pop-Location

# 2. 构建单文件多入口 Release 客户端（含内置只读服务与 SCM 安装入口）
Push-Location ui
cargo clippy
cargo build --release
Pop-Location

# 启动桌面端
.\ui\target\release\rs-search-ui.exe
```

## License

本项目采用 [MIT License](LICENSE) 开源。
