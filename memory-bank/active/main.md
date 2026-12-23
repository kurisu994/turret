# main · M1.1 多仓与日常同步

## 目标

在 11C 已接入的分支操作（新建、重命名、删除、Checkout、Merge、Rebase）、`Branches`/`RefTree` 引用树与 `Sync`/`Branch`/`Push` 工具栏之上，完成 **11D**（Clone 对话框与进度、单仓身份配置、b08–b09 验收及三目录隔离核验）。明确 11C 3 项 P0 与 `11A-P0-02` 的收敛时点，再推进 **11I** 端到端集成与 **G-M1.1** 累计验收。

## 验收标准

- **数据保护（高危 P0）**。11B `R2-P0-01`（普通 Fetch 强制 prune）已在 11C 修复；当前未关闭的高危数据风险为：11C `C-R1-P0-01`（非快进 Merge / `--no-ff` / Rebase 覆盖被忽略本地文件）、`C-R1-P0-02`（强制删除缺 `expectedOid` 回退 `git branch -D`）、`C-R2-P0-01`（`update-ref` 删分支缺 `--no-deref` 可能误删本地符号引用目标甚至当前分支），以及 11A `P0-02`（Clone 清理缺可信基线、等长改写、链接调换或进程未确认退出时须保留现场并提示）。
- **11C 与前序重点回归**。复核 11C 重点 P1：`C-R1-P1-04` 前端恢复未清除后端 `needs_recovery`、`C-R1-P1-09` 工具栏按 `actionId` 去重与 Branch 异步关表跨仓污染、`C-R1-P1-13` 外部改上游不推进版本致旧引用误 Publish、`C-R2-P1-01` 普通删除跳过上游判断、`C-R2-P1-02` linked worktree 占用遗漏 Rebase/Bisect、`C-R2-P1-03` 纯 OID 建分支丢自动跟踪、`C-EX-P1-01` Fetch 截断含 `/` 远端名、`C-R1-P1-10` 部分 Pull/Merge 子进程缺隔离环境，以及 `C-R2-P2-01` `expectedOid` 同步共享金样与 TS 负例。去重后 11B 其余未关闭 0 P0 / 10 P1 / 4 P2，`11A.4` 只读样仓核实仍 PENDING。
- **11D**。验证 `CloneDialog`/`CloneProgress`（b01 Clone 界面子项、b08 实时阶段百分比解析、取消清半成品与交付竞争）和 `RepoIdentity` + `repo_get_identity`/`repo_set_identity`（b09 严格通过 `git config --local` 读写清除 `user.name`/`user.email`/`commit.gpgSign`，三目录隔离且零改写宿主 `~/.gitconfig`）。门禁脚本与测试同样禁止只读真实 `bookmarks.json`。
- **后续签收**。11I 端到端集成，再按 [实施计划 §5.2](../../docs/IMPLEMENTATION_PLAN.md) 累计验收 G-M1.1，核对前序回归、U11、Q11、P11 正式采样与跨平台契约。未实测与未通过分别记录。

## 备注

2026-12-23 核对 [进度账本](../../docs/PROGRESS.md) 的 `TX-11C-001` 与 Git 历史。11C 基线为 `05017ec`（此前合入 `5c9c8ef` MITNC-1.0 许可证与 `05017ec` `.node-version` 切至 `lts-krypton`、`pnpm-workspace.yaml` 放行 esbuild），实现、测试与账本依次为 `f4388e0`、`9a6763c`、`b31794b`、`2c51eda`。本地 11/11 全绿，Rust 504 通过、1 忽略，前端 379 通过；Codex R2 终验 FAIL，余 3 P0 / 12 P1 / 5 P2（11B 残余 21 项关闭 5 项、1 项与 11C 重叠，余 0 P0 / 10 P1 / 4 P2；11A `P0-02` 仍 OPEN），按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3。

当前工作区（相对 `2c51eda` 未提交、未完成验收）已启动 11D 实现：`CloneDialog.svelte`、`CloneProgress.svelte`、`RepoIdentity.svelte`、`11D.1`/`11D.2` 单测、`lib.rs` 接入 `repo_get_identity`/`repo_set_identity`，以及 `cli_writer.rs`、`App.svelte`、`cases/b.rs`、`tests/ui/b.test.ts` 的 b08–b09 扩展；账本中 11D 仍为 `PENDING`，待跑完门禁与独立终验后再结算。
