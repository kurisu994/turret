---
name: 11-desktop-platform
description: Tauri 启动、窗口权限、系统环境与进程监管
paths:
  - "src-tauri/src/main.rs"
  - "src-tauri/src/desktop.rs"
  - "src-tauri/src/desktop/**"
  - "src-tauri/src/platform.rs"
  - "src-tauri/src/platform/**"
  - "src-tauri/src/env_fix.rs"
  - "src-tauri/src/env_fix/**"
  - "src-tauri/Cargo.toml"
  - "src-tauri/build.rs"
  - "src-tauri/tauri.conf.json"
  - "src-tauri/capabilities/*.json"
---

# 桌面与平台适配

## 启动链路

- `build.rs` 运行 `tauri_build`。`main.rs` 调用 `lib.rs` 导出的 `turret_lib::run()`。应用组装在 `desktop/startup.rs`，窗口生命周期在 `desktop/window.rs`，命令注册表仍在 `lib.rs`。
- `tauri.conf.json` 的 `devUrl` 与 Vite 端口一致，构建读取 `../dist`。`main` 初始 1280 × 800，最小 900 × 600。验证窄窗、屏幕移除和缩放后的布局。
- `capabilities/default.json` 限定 `main` 和 `repo-*`。按窗口及操作授予最小权限。改图片预览协议同时核对 CSP 与资源生命周期，不能关闭 CSP 解决加载失败。
- Rust 2021、Tauri 2。Tokio 只用 `sync`、`time`、`process`、`rt-multi-thread`，无 `macros`。测试显式构造运行时，依赖或权限变更须按冻结流程协调。

## 进程和路径

- `env_fix.rs` 处理非阻塞 PATH 补全与进程执行。macOS 首帧不等待登录 shell。平台差异集中到 `platform.rs` 的适配器，Windows 必须将 `CREATE_NO_WINDOW`（`0x08000000`）落到实际进程。
- 用共享构造器传原生参数。后台 `BackgroundNonInteractive` 设 `GIT_TERMINAL_PROMPT=0` 等，`ForegroundInteractive` 保留 Askpass、GCM 与签名交互。
- 取消要区分发出请求、进程退出和管道排空。核对整树身份与退出结果，未确认退出时保护写入范围及临时数据。保留超时和回收失败诊断并脱敏。
- 文件系统路径、Git 字节路径与显示文本分离。覆盖 Windows 盘符、UNC、扩展前缀和 POSIX 字面反斜杠，不能全局替换分隔符。换行与末尾换行标记需往返一致。

## 平台门禁

`scripts/check-platform-branches.mjs` 只登记 `platform.rs` 中 windows、macos、linux 各自的 `pub mod os_adapter` 与对应 `pub use`。不要在其他源文件或测试新增平台 `#[cfg]`。Linux 适配器不代表 Linux 已列为交付目标。

按 [AGENTS.md](../AGENTS.md) 跑 `platform_args`、`contract_platform_` 和 `pnpm run check:platform-branches`。核对图标、登记项、目标编译和故障注入。缺 SDK 时的同源适配器检查仅证明本地契约。
