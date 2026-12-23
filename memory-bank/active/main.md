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

2026-12-23 完成 11D（Clone 弹窗与进度、单仓身份面板、后端 `git config --local` 读写与测试隔离接线、b08–b09 验收）小步提交（`2d7adaf`、`8639195`、`9b703a7`、`9857e6f`）与账本结算（`TX-11D-001`）。本地 11/11 全绿，Rust 519 通过 / 0 失败 / 1 忽略，前端 405 通过（unit 337 + contract 21 + ui 47）；Codex R2 终验 FAIL，R1 19 项 7 FIXED / 12 PARTIAL，余 1 P0（D-R2-P0-01）/ 11 P1（7 高优）/ 6 P2，11C 残余 3 P0 与 11A `P0-02` 仍 OPEN，按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3，下一步进入 11I 与 G-M1.1。

2026-12-23 完成 11I（端到端集成验收与 G-M1.1 前序收口：Clone 中断后同源重克与登记、并发双仓单仓身份与提交、分支浏览/Checkout/Amend/Publish、两种 Pull 与冲突恢复、多窗焦点与前台认证，并收敛 11D R2 指定残余）小步提交（`9243831` 后端、`036824b` 前端、`c87cf7a` 测试）与账本结算（`TX-11I-001`）。本地 11/11 全绿，Rust 531 通过 / 0 失败 / 1 忽略，前端 407 通过（unit 337 + contract 21 + ui 49）；Codex R2 终验 FAIL，R1 16 项 5 FIXED / 11 PARTIAL，余 1 P0（`I-R2-P0-01` 身份配置实际写入期间目标归属）/ 15 P1（11 高优）/ 4 P2，其中 `I-R2-P1-07`/`08`/`09`/`11` 为删除或放宽既有断言的断言保护违规；11D 残余 `D-R2-P0-01`、`D-R2-P1-01`、`D-R2-P1-06` 仍部分关闭，11C 残余 3 P0 与 11A `P0-02` 仍 OPEN；按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3。G-M1.1 未通过，后续处理待灰宝裁决，不进入 12P。

2026-12-23 完成登记剩余问题修复（M1.1 登记残余收敛：11I R2 残余 1 P0 / 15 P1 / 4 P2、断言保护恢复、11D 仍部分关闭残余及历史 11C 3 项 P0 与 11A-P0-02）小步提交（`aaa3cf8` 后端、`f2a3670` 前端、`7311d5a` 测试）与账本结算（`TX-RES-001`）。本地 11/11 全绿（沿用 18:31–18:35 独立门禁，收口前核对工作区与门禁前快照一致），Rust 549 通过 / 0 失败 / 1 忽略，前端 412 通过（unit 337 + contract 21 + ui 54）；Codex R2 终验 FAIL，R1 22 项已关闭 2 / 部分关闭 18 / 未关闭 2，余 3 P0（`RES-R2-P0-01` 真实身份配置由 Rust 直接发布并替换真实 config，含 Q11 红线违规；`RES-R2-P0-02` Pull 与合并的忽略文件保护仍有遗漏；`RES-R2-P0-03` Clone 清理仍可删除归属不明确的外来文件）/ 15 P1（13 高优，含 `RES-R2-P1-11` Windows 编译与 x64 结构布局错误、`RES-R2-P1-12` hook 断言失败可能被吞掉、`RES-R2-P1-13` 新增平台提前返回）/ 5 P2；冻结争议 `RES-R1-P1-12`（lib.rs、platform.rs、App.svelte）仍待灰宝裁定，Codex 认为即使批准也不改变 FAIL；11D 其余登记残余维持历史登记，C-R1-P0-01 与 11A-P0-02 的关联问题仍列为 P0；按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3。G-M1.1 未通过、未启动，后续处理待灰宝裁决，不进入 12P。
