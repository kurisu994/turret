# Turret

Turret 是面向 macOS 14+（Apple Silicon、Intel）和 Windows 10/11 的桌面 Git 客户端。它把日常开发中最常用的三件事放在同一窗口里，方便你检查改动、选择要提交的内容、编写提交说明。客户端沿用本机 Git 的配置、签名和 Hooks，AI 起草提交说明是可选功能。

## 现在能做什么

- 在 **Working Copy** 按文件暂存或撤销暂存。部分暂存的文件可以切换查看 Unstaged（Index → 工作区）与 Staged（HEAD → Index），右栏提供 Unified 文本差异、图片对比和权限或纯重命名信息。
- 在**提交面板**分别编辑 Subject 和 Body，查看 Hook 输出，或从暂存内容生成流式 AI 草稿。请求生成时，客户端会将暂存改动的上下文发送到配置的 OpenAI 兼容端点。使用前请核对端点和暂存内容。
- 用 **Bookmarks** 组织仓库，用 Open Quickly（macOS `Cmd+Shift+O`，Windows `Ctrl+O`）快速打开。在 History 中浏览提交、选择父提交查看差异。11B 已接入 Amend 和 Fetch、Pull、Push 的基础流程。

## 交付状态

截至 2026-12-22，`main` 的进度记录为 `2383856`，应用版本为 `0.1.0`。下列结果取自 [进度账本](docs/PROGRESS.md) 和提交历史。

- **M1.0 已带豁免交付**（`DONE_WITH_WAIVER`）。本地看码、文件暂存、普通提交与 AI 提交说明已接通。凭据与端点绑定、SVG 在真实 WebView 中的渲染证据和监听时序仍需跟进。
- **M1.1 推进至 11B**。`eb05eda`、`aaf6394`、`369cab3` 分别落地后端同步、前端接线和回归测试。11 项本地门禁全部通过，**R2 终验仍为 FAIL**，遗留 1 个 P0、15 个 P1、5 个 P2。下一波 11C 计划补齐分支操作、菜单与工具栏，11D 再接入 Clone 对话框和单仓身份设置。跨平台实机验收仍有待签项。

> **建议在可丢弃的测试仓库中试用。** 普通 Fetch 当前会传入 `--prune`，当远端映射包含标签或启用 `fetch.pruneTags` 时可能删除本地独有标签。11A 的 Clone 清理误删风险仍未关闭，单独计入 11A。详见 [主线验收条件](memory-bank/active/main.md)。

## 开发环境

| 工具 | 仓库要求或实测版本 |
| --- | --- |
| Node.js | [版本文件](.node-version) 固定 `24.12.0`，[engines.node](package.json) 要求 `>=24.12.0` |
| pnpm | 使用 `pnpm-lock.yaml` 安装。仓库未固定 pnpm 版本，11B 记录为 `12.30.1` |
| Rust / Cargo | [Cargo.toml](src-tauri/Cargo.toml) 声明 Rust `1.92` 起、Edition 2021。静态检查需要 rustfmt、Clippy |
| 系统 Git | 读写均需可执行的 `git`。仓库未声明最低版本，11B 记录为 `2.54.0` |
| 桌面及测试工具 | 准备目标系统的 Tauri 2 原生构建环境与 WebView。AI 的 HTTPS 请求使用系统 `curl`。部分 Git 夹具需要 Python 3，媒体测试需要 `dwebp`、`ffmpeg`、`xmllint` |

### 启动桌面客户端

在仓库根目录执行，使用 fnm 时可按版本文件切换 Node。

```sh
fnm use
pnpm install --frozen-lockfile
pnpm run tauri dev
```

Tauri 会自动启动 Vite，开发地址固定为 `http://localhost:1420`，请保持该端口空闲。只调前端可单独运行 `pnpm run dev`。浏览器预览无法验证原生窗口、菜单和真实 Git 命令。

### 常用检查

根目录下运行前端检查与跨平台检查。`check` 包含 Svelte 检查和 TypeScript 类型检查，`lint` 还会执行项目静态规则。

```sh
pnpm run check
pnpm run lint
pnpm run test:unit
pnpm run test:contract
pnpm run test:ui
pnpm run build
pnpm run check:platform-branches
```

Rust 命令从 `src-tauri/` 执行。依赖已缓存时可给测试加 `--offline`。

```sh
cd src-tauri
cargo fmt --all -- --check
cargo check --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

定向验证 11B 历史视图可在根目录运行 `pnpm run test:unit 11B.2.test.ts`，验证同步与认证可在 `src-tauri/` 运行 `cargo test --locked --test wave_11b`。

| 根目录命令 | 适用场景 |
| --- | --- |
| `pnpm run preview` | 预览 `pnpm run build` 生成的 `dist/` |
| `pnpm exec tauri build --no-bundle` | 构建桌面二进制。当前 [Tauri 配置](src-tauri/tauri.conf.json) 关闭安装包打包 |
| `pnpm run perf 10P` | 输出冻结的测量条件。`P10`、`P11` 等正式阶段尚未实现真实采样，脚本会明确失败 |

## 架构与目录

前端从 `src/main.ts` 挂载 `App.svelte`。用户动作经类型化 IPC 进入 Rust，后端读取 Git 或排队执行写操作，再将带版本的快照和进度交给对应窗口。

| 路径 | 职责与当前技术栈 |
| --- | --- |
| [src/components/](src/components/) · [src/stores/](src/stores/) | Svelte 5.62.0 Runes、TypeScript 5.9.3、Vite 6.4.6、Tailwind CSS 4.3.5。TanStack Svelte Virtual 3.14.4 负责等高虚拟列表，Shiki 3.23.0 在 Worker 中高亮 |
| [src/lib/](src/lib/) · [src-tauri/src/](src-tauri/src/) | 前端 `ipc.ts` / `ipc_m11.ts` 对应 Rust `ipc.rs` / `ipc_m11.rs`。`lib.rs` 注册命令、管理窗口与事件，长任务通过 Channel 回传。Tauri Rust 2.13.1、JS API 2.13.0、CLI 2.13.1 |
| [src-tauri/src/git/](src-tauri/src/git/) | `state.rs` 与 `reader.rs` 通过文件系统和只读 Git CLI 探测状态、历史与差异。`cli_writer.rs` 以独立参数调用系统 Git 执行写入 |
| [repo_manager.rs](src-tauri/src/repo_manager.rs) · [watcher.rs](src-tauri/src/watcher.rs) | 按仓库管理会话和串行写队列，使用标准库与 Tokio 1.55.0 定向探测、防抖并重扫 |
| [src-tauri/src/ai/](src-tauri/src/ai/) | 从冻结的 Index 构造上下文，解析 SSE，按需使用系统凭据存储。HTTP 走标准库，HTTPS 走系统 `curl` |
| [tests/](tests/) · [src-tauri/tests/](src-tauri/tests/) · [scripts/](scripts/) | Vitest 3.2.7 单元、契约与 UI 测试，Rust 集成测试、共享金样和门禁脚本 |

版本取自 [pnpm 锁文件](pnpm-lock.yaml) 与 [Cargo 锁文件](src-tauri/Cargo.lock)。规格中的 `git2`、`notify`、`reqwest`、`keyring` 是设计选型，当前应用未直接依赖这些库。

## 继续阅读

- [产品与架构规格](docs/PROJECT_SPEC.md) 描述目标体验和里程碑范围。
- [实施计划](docs/IMPLEMENTATION_PLAN.md) 定义波次、契约和晋级门禁。[进度账本](docs/PROGRESS.md) 记录实际结果与豁免。
- [Agent 协作规则](AGENTS.md) 和 [记忆银行索引](memory-bank/README.md) 提供修改边界、路径规范与分支交接入口。

## 许可证

本项目采用 [MIT + NO CLAUDE License (`MITNC-1.0`)](LICENSE)（`SPDX-License-Identifier: LicenseRef-MITNC-1.0`）发布。除协议第 2 节定义的受限方（Anthropic, PBC 及其关联方、受托人员与相关爬虫、训练及评测管线）外，其余个人与组织均享有标准 MIT 式的宽松使用、修改、分发与商用授权。
