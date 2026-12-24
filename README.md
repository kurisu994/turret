# Turret

Turret 是面向 macOS 14+（Apple Silicon、Intel）和 Windows 10/11 的图形化 Git 客户端。第一阶段以 Tower 约 80% 的常用功能为目标，最先解决两个问题：**我在哪条分支上？现在合并会改哪条分支？**

> 开发预览，建议只在可丢弃的测试仓库试用。分支与合并已有操作入口，真实桌面流程仍待验收。Pull、Clone 取消清理和仓库身份写入仍有[未解决的数据保护问题](docs/M1_1_WRITE_SAFETY.md)。80% 是产品方向，不是当前完成度。

## 把功能分支合入 main

1. 从 **Bookmarks** 打开已有仓库。单击侧边栏分支查看 **History**，不会切换工作区。双击本地分支或选择 **Checkout** 才会切换。
2. 在 `main` 上新建并切换到 `feature/login`。修改文件后到 **Working Copy** 检查 Diff，按文件暂存，核对 **Staged** 后提交。**Unstaged** 不是这次提交的内容。
3. 确认工作区没有待处理的改动，切回 `main`。右键 `feature/login`，选择 **Merge into current**，确认“将 feature/login 合并到当前分支 main”。选反了就取消。**Rebase current onto…** 会重放当前分支的提交，不是同一个操作。
4. 遇到冲突，回到 **Working Copy** 查看文件，自行在编辑器中解决后回到 Turret 暂存并 **Continue**，或 **Abort** 中止。合并没有 **Skip**。完成后在 History 检查结果，合并提交可切换父提交查看差异。
5. 确认上游再 **Push**；没有上游时使用 **Publish**。浏览远端跟踪分支不代表已建立本地分支，当前直接检出远端引用会进入分离头状态。

## 目前的边界

- 已接入本地分支新建、切换、重命名、删除、Merge 和 Rebase。合并对话框确认方向和策略，不提供逐文件合并预演。远端分支管理、完整提交拓扑和分支间比较不能按已交付计算。
- 支持书签、快速切仓、文件级暂存、图片和文本 Diff、Amend 与基础同步。Clone 进度与取消、单仓身份设置已有界面，相关风险见上方提示。
- 沿用系统 Git 配置、签名和 Hooks。AI 起草说明是可选功能；主动生成时会将暂存内容的上下文发到所配置的端点，请先核对。
- 当前仍在 M1.1，未通过累计验收。下一步看[分支流程验收顺序](docs/IMPLEMENTATION_PLAN.md#第一阶段验收顺序)，实际结果与未验项看[进度账本](docs/PROGRESS.md)。

## 开发环境

| 工具 | 仓库要求或实测版本 |
| --- | --- |
| Node.js | [版本文件](.node-version) 使用 `lts-krypton`，`engines.node` 要求 `>=24.12.0` |
| pnpm | 使用 `pnpm-lock.yaml` 安装，本机验证版本 `12.30.1` |
| Rust / Cargo | [Cargo.toml](src-tauri/Cargo.toml) 声明 Rust `1.92` 起、Edition 2021。静态检查需要 rustfmt、Clippy |
| 系统 Git | 读写均依赖本机 `git`，本机验证版本 `2.54.0` |
| 桌面及测试工具 | 准备目标系统的 Tauri 2 原生构建环境与 WebView。AI 的 HTTPS 请求使用系统 `curl`。部分 Git 夹具需要 Python 3，媒体测试需要 `dwebp`、`ffmpeg`、`xmllint` |

### 启动桌面客户端

在仓库根目录执行。以下是普通开发启动方式，会使用应用数据目录，**不是隔离验收命令**。请勿用真实工作仓做写入试验。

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

只核对分支菜单和工具栏时，在根目录运行 `pnpm run test:unit 11C.2.test.ts 11C.3.test.ts`。真实 Git 对照在 `src-tauri/` 运行 `cargo test --locked --test acceptance b07_branch`。前端内存测试和后端 Git 测试都不能代替桌面操作。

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

版本取自 [pnpm 锁文件](pnpm-lock.yaml) 与 [Cargo 锁文件](src-tauri/Cargo.lock)。

## 继续阅读

- [产品与架构规格](docs/PROJECT_SPEC.md) 描述目标体验和里程碑范围。
- [工作台改版方案](docs/UI_REDESIGN.md) 记录与 Tower 的界面对比、分支与提交图设计、改版顺序和验收方法。
- [实施计划](docs/IMPLEMENTATION_PLAN.md) 定义波次、契约和晋级门禁。[进度账本](docs/PROGRESS.md) 记录实际结果与豁免。
- [Agent 协作规则](AGENTS.md) 和 [记忆银行索引](memory-bank/README.md) 提供修改边界、路径规范与分支交接入口。

## 许可证

本项目采用 [MIT + NO CLAUDE License (`MITNC-1.0`)](LICENSE)（`SPDX-License-Identifier: LicenseRef-MITNC-1.0`）发布。除协议第 2 节定义的受限方（Anthropic, PBC 及其关联方、受托人员与相关爬虫、训练及评测管线）外，其余个人与组织均享有标准 MIT 式的宽松使用、修改、分发与商用授权。
