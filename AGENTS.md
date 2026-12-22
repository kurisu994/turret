# Turret 协作规则

Turret 是面向 macOS 和 Windows 的桌面 Git 客户端。优先保证用户能看清提交范围、预判操作影响，并在失败后找回原有改动。

## 开始工作

1. 用中文沟通，命令、类型、API 保持英文。先看 `git status --short --untracked-files=all`、当前分支和基线，保留已有修改。公共函数与复杂逻辑用中文说明意图和约束。
2. 从 [记忆银行](memory-bank/README.md) 进入项目共识和当前分支任务。核对 [产品规格](docs/PROJECT_SPEC.md)、[实施计划](docs/IMPLEMENTATION_PLAN.md) 的相关条目，续接波次时先读 [进度账本](docs/PROGRESS.md) 的检查点、失败项和下一步。以源码和锁文件判断实际能力，发现偏差要说明。
3. 除 AI 提交说明外，交互有疑问时用专用测试仓库在本机 Tower 求证，记录版本、焦点、按键、截图和 Git 结果。涉及产品取舍时列明差异请用户裁定。
4. 按实施计划并行时，协调者先冻结契约和文件范围，只并行互不相交的写入。共享入口、依赖、契约、全局样式与账本由协调者回收权限后串行修改。实现者与独立验收者分开。重大架构、数据结构、协议或迁移变更先说明影响并取得确认。

## 技术栈与架构边界

- **前端**用 Svelte 5 Runes、严格 TypeScript、Vite 6、Tailwind CSS 4、TanStack Svelte Virtual 和 Shiki Worker。使用 `.node-version`、fnm、pnpm。只由包管理器生成锁文件。组件消费 `src/app.css` 的设计变量和 store，禁止直接执行 Git 或自行推断仓库状态。
- **桌面端**用 Tauri 2、Rust 2021（最低 1.92）、Serde、thiserror、UUID 和 Tokio 1。`src-tauri/Cargo.toml` 中 Tokio 只启用 `sync`、`time`、`process`、`rt-multi-thread`，不启用 `macros`，不用 `tokio::select!`、`join!`、`try_join!`、`#[tokio::test]` 等。测试用运行时 Builder。冻结期不得自行增依赖、改特性、手改锁文件或扩大 Tauri 权限。
- **IPC** 经 `src/lib/ipc.ts` 和 `ipc_m11.ts` 对接 `src-tauri/src/ipc.rs` 与 `ipc_m11.rs`。`lib.rs` 的 `with_ipc_commands!` 生成注册表和 handler。改契约同步更新两端校验、动作或命令清单、共享金样与正反向测试。未交付入口明确禁用或返回 `NotImplemented`，禁止用成功桩替代接线。
- **Git 读取**用 `git/state.rs`、`git/reader.rs` 的文件系统探测与只读系统 Git。监听只触发重扫。新结果按仓库、会话、选择和版本过滤。路径原始字节与显示文本分开，保留换行、二进制、重命名和部分暂存语义。大 Diff 走摘要与分片。
- **Git 写入**由 `repo_manager.rs` 按规范 gitdir 串行调度，`git/cli_writer.rs` 传独立 argv。写前复核仓库与预期版本，写后无论成败、取消都重扫 HEAD 和 Index。禁止拼接 shell、删除外部 `index.lock`、静默覆盖改动、自动强推或把拒推和冲突报为成功。Clone 只清理归属明确且进程树已退出的本次临时数据。
- **存储与凭据**须分区管理。书签、布局和偏好放应用数据区，禁止在用户工作区写客户端私有文件。仓库身份仅允许按用户选择通过 `git config --local` 修改 `user.name`、`user.email`、`commit.gpgSign`，不直接改写配置文件或全局配置。AI 使用冻结的 Index，禁止按文件名暗中过滤暂存内容。凭据按需存取于系统凭据库，不回传明文，日志、错误与证据均脱敏。AI 和高亮不得持有写锁。

## 脚本强制规则

- [lint.mjs](scripts/lint.mjs) 禁止 `src/` 和 `tests/` 使用 `as unknown as`。生产 `src/` 还禁用 `console.log`、`console.debug`、`@ts-ignore`、`@ts-nocheck`。只有 `src/lib/ipc.ts` 可直接引用 `@tauri-apps/api`。`src/lib/actions.ts` 中 `eventId` 只允许字母、数字和 `- / : _`，不能含点。按钮、菜单、快捷键共用能力判断，文本输入优先原生撤销。
- [check-platform-branches.mjs](scripts/check-platform-branches.mjs) 扫描 `src-tauri/` 下除 `target/` 外的 Rust 文件，含测试。`REGISTERED_PLATFORM_CFG_MANIFEST` 按文件、cfg 表达式、所属项双向比对。只登记 `platform.rs` 的 Windows、macOS、Linux 三组 `os_adapter` 模块与对应导出，共六项。禁止在业务和测试中另开平台条件分支，不得以等量替换或放宽检查绕过白名单。
- macOS 异步补全登录环境。Windows 的 Git 进程必须走 `CREATE_NO_WINDOW`。后台非交互禁用提示，用户主动操作保留认证与签名交互。取消需确认进程树退出，不能靠前端隐藏进度表示成功。

## 测试隔离红线

- 每例使用独立临时根、固定身份和时间、受控 Git 配置、应用数据目录及端口。测试 Git 写入另建临时仓，禁止拿本仓、用户工作仓或共享 refs 的 worktree 作试验。远端使用本地 bare 仓和双克隆，AI 使用本地 SSE 服务和假凭据。
- 禁止读写真实应用数据，即使只读书签哨兵也不允许。用 `AppState::with_data_dir` 注入隔离目录，诱饵目录独立。宿主 `~/.gitconfig` 仅允许既有只读摘要审计，禁止输出原文。禁止污染真实签名、认证、Hooks 和废纸篓。
- 只读探针设 `GIT_OPTIONAL_LOCKS=0`，前后核对 Git、Index、refs 和工作区字节。竞态用可控屏障复现。禁止通过弱化断言、零匹配、跳过、重试到绿或模拟成功宣称通过。

## 本地门禁

按范围先跑定向检查。波次集成按 [实施计划 §4–5](docs/IMPLEMENTATION_PLAN.md) 记录候选版本、命令、退出码、实际用例数和未验项。

| 工作目录 | 命令 |
| --- | --- |
| 根目录 | `pnpm install --frozen-lockfile`（准备环境），`pnpm run check`、`pnpm run lint`、`pnpm run build` |
| 根目录 | `pnpm run test:unit`、`pnpm run test:contract`、`pnpm run test:ui`、`pnpm run check:platform-branches` |
| `src-tauri/` | `cargo fmt --all -- --check`、`cargo check --locked --all-targets`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked` |
| `src-tauri/` | `cargo test --locked --test acceptance contract_`、`cargo test --locked --test acceptance contract_platform_`、`cargo test --locked --lib platform_args` |

涉及原生依赖、权限、跨端注册或阶段收口时，在根目录运行 `pnpm exec tauri build --no-bundle` 并启动真实桌面程序验证双向 IPC。`pnpm run perf 10P` 只输出基线。分别说明自动化结果、独立终验和异机实测，缺少异机环境按 `DEFERRED_CROSS_HOST` 登记，本机失败不能转成延期。

## Git 提交

只在任务授权范围内提交，逐项核对暂存路径、`git diff --cached --check` 和完整暂存差异。首行用 `[emoji] type(scope): 主题`，中文主题以动词开头，首行不超过 50 字，例如 `🧪 test(11B): 补齐同步取消回归`。正文简述做了什么和原因，不加 co-author 或生成工具署名。未经明确授权不推送、不发布。

## 记忆银行

[记忆银行 README](memory-bank/README.md) 是索引与写入规则入口。共识层 `00-project.md`、`1X-*.md` 记录稳定约定，任务层 `active/<branch>.md` 维护分支目标和验收，个人层 `journal/<dev>.md` 核实归属后只追加，归档层 `archive/YYYY-MM/` 保存完结决策。会话收尾按该 README 的写入门槛判断，有实质增量才更新所属层。
