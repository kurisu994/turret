# Turret 项目共识

Turret 是 macOS 14+ 与 Windows 10/11 上的图形化 Git 客户端。第一阶段以 Tower 约 80% 的常用功能为目标，优先管理分支、合并代码和处理冲突。用户应能分清正在浏览的引用与当前分支，知道提交会包含什么、合并会改动哪条分支、失败后如何继续或中止。AI 提交说明是可选扩展，不引入 Issue 或 PR 审批工作流。

## 一次操作如何流转

1. **窗口与选择**。`src/main.ts` 挂载 Svelte 5 应用。`App.svelte` 协调书签和仓库视图，左栏决定上下文，中栏显示工作区或历史，右栏展示所选差异或提交详情。`src/stores/` 的 Runes 状态按仓库隔离选择、草稿、焦点与布局。
2. **跨进程调用**。TypeScript 通过 `src/lib/ipc.ts` 及其 M1.1 扩展调用 Tauri 2。`src-tauri/src/main.rs` 调用 `turret_lib::run()`，`lib.rs` 统一注册命令，`desktop/startup.rs` 组装窗口、菜单、事件与 Rust 服务。Serde 负责 DTO 序列化，共享 JSON 金样约束两端。
3. **仓库真值**。`RepoManager` 以规范 gitdir 识别工作区。读端通过文件系统与只读 Git CLI 取得状态、历史、Diff。写端在每仓队列中调用系统 Git，重扫后发布新快照。外部文件变化、窗口聚焦和手工刷新都应回到这条读路径。
4. **耗时任务**。Rust 使用 Tokio 管理异步任务。流式操作带身份和序号，界面在用户切换仓库或更改选择后丢弃过期结果。AI 读取固定的暂存快照，经 OpenAI 兼容 SSE 返回草稿，用户决定是否提交。Shiki 高亮在 Worker 执行，长列表由 TanStack 虚拟化。

前端构建用 pnpm、Vite、Tailwind CSS，测试用 Vitest 与 Rust 测试框架。精确版本和启动命令见 [根 README](../README.md)。设计文档中的备选库只在实际引入后计入技术栈。

## 共同语言与边界

- `repoId` 标识工作区。同一工作区的别名应聚焦同一窗口，linked worktree 即使共享引用也要区分独立 Index、HEAD 和窗口会话。
- `stateVersion` 标记发布的仓库状态，`indexVersion` 标记暂存内容。编辑未暂存文件可以只推进前者。`requestId` 区分请求，`operationId` 关联写操作、进度与取消。版本和身份必须一起核对。
- **Unstaged** 比较 Index 与工作区，**Staged** 比较 HEAD 与 Index。未出生分支以空树为提交基准。Amend 生成说明时取首父与 Index 比较，修正根提交时仍用空树。
- 仓库是用户数据。不得隐式改引用、删锁、覆盖外部修改或在工作区保存私有元数据。书签、布局、偏好归应用数据区，凭据归系统凭据库，仓库身份归 Git 标准本地配置。
- 接口已注册、自动化通过、独立验收通过和双端实机签收是不同结论。产品范围看 [规格](../docs/PROJECT_SPEC.md)，验收口径看 [实施计划](../docs/IMPLEMENTATION_PLAN.md)，实际结果看 [进度账本](../docs/PROGRESS.md)。

## 工程里程碑（不是产品优先级）

- **M1.0** 负责本地看码、文件暂存、普通提交、Hooks、AI、窗口与菜单。**M1.1** 扩展多仓、Clone、仓库身份、历史、Amend、分支与同步。
- **M1.2** 规划 Split、Hunk、文件菜单、Stash、Remotes、Tags、历史操作和受保护的强推。
- **M2** 规划行级操作、拓扑与检索、指针拖拽、撤销及后台同步。**M3** 规划交互变基、冲突向导、子模块、快捷动作和双端分发。

第一阶段按[日常分支流程](../docs/IMPLEMENTATION_PLAN.md#第一阶段验收顺序)验证，工程里程碑仍约束晋级。先按[索引](README.md)查当前分支任务和路径规范，不能从历史波次自动推断下一步。
