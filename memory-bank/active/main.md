# main · M1.2 核心功能开发收口

## M1.2 当前状态（2027-01-02）

项目总目标是完整替代 Tower 并向外分发。M1.2 核心功能开发已收口：Wave 1–4B（`2239458` 至 `4f7dfac`，共 31 笔提交）均已通过各波次独立门禁与 codex 只读终审，并全部推送至 `origin/main`，当前基线为 `main@4f7dfac`。此处指代码开发交付，不等同于真机累计验收通过。

- **Wave 1 Split Diff `12A.3`**：`2239458` 至 `e14ddde`。
- **Wave 2A/2B `ipc_m12` 与工作区操作**：Wave 2A（`b7c5573` 至 `0a8d04b`）新增 `ipc_m12` 契约及 Hunk、Discard、Trash、Ignore 后端；Wave 2B `12B.3`（`f20904b` 至 `f8c921e`）完成纯前端界面。
- **Wave 3A/3B Stash、历史操作与安全强推**：Wave 3A（`366d01b`、`8a0f9f6`）完成后端与前端 IPC 协议；Wave 3B（`192baba` 至 `0f7a87c`）完成 Stash `12B.4`、History Revert/Reset `12C.2`（不含 Cherry-pick）及带租约的安全强制推送 `12C.3` 纯前端界面。
- **Wave 4A/4B Remotes `12D`、Tags `12E` 与 `12I` 集成**：Wave 4A 后端（`d5790d5` 至 `f74faab`）第 7 轮终审 `PASS_WITH_ISSUES`（0 P0 / 0 P1 / 9 项既有非阻断 P2）；Wave 4B 纯前端与 `12I` 集成（`c6b29e9` 至 `4f7dfac`）第 5 轮终审 `PASS`（0 P0 / 0 P1 / 17 项既有非阻断 P2），9 项独立前端与红线门禁通过（contract 24/24、unit 671/671、ui 198/198，`check`/`lint`/`build` 0 错误）。
- **当前关键事实**：Rust、TypeScript 与 `tests/fixtures/contracts/ipc-commands.json` 的 IPC 契约一致，共 **63 条**命令；最低支持 **Git ≥ 2.40**（`MIN_SUPPORTED_GIT_VERSION = "2.40.0"`）。
- **延后到 M2**：发起 Cherry-pick（`20B.1`）以及 Reveal in Finder / Explorer。
- **待完成验收**：`G-M1.1` 真机 10 分钟认证冒烟仍待用户择机完成，完成前不标记 `G-M1.1` 通过；M1.2 累计桌面验收（`G-M1.2`）也尚未签收。Windows 完整编译链接仍为 `DEFERRED_CROSS_HOST`。
- **下一步**：`20P → M2`，先只读梳理规划与波次方案；按用户安排，M2 开发暂不启动，等待用户指令。

## M1.1 历史目标与验收记录

以下记录保留 M1.1 当时的结论。其中“未提交”“12P 仍不启动”等表述反映当时状态，当前进度以上文 M1.2 状态为准；写入安全专项的约束继续有效。

## 目标

第一阶段先做日常能用的图形化 Git 客户端，以 Tower 约 80% 的常用功能为目标，优先把**分支管理和合并**做顺。先用已有仓库走通查看本地与远端分支、创建与切换、查看历史和差异、提交、合并、处理冲突及推送。用真实桌面操作和 Git 结果确认可用性，不能仅凭菜单存在或单测通过计算覆盖率。

按[第一阶段验收顺序](../../docs/IMPLEMENTATION_PLAN.md#第一阶段验收顺序)先做第 1、2 步，再补同步和多仓。现有菜单和后端命令已接通，先查实际缺口，不重写已有功能。

- **M1.1 历史基线与第 1–4 步 / step3b 桌面验收进展（2026-12-26 至 2026-12-27）**：
  - **第 1、2 步与 r2d 收口**：2026-12-26 于 `main@4a4e9cd` 在 D0 隔离环境通过第 1、2 步实机验收（0 P0 / 0 P1 / 3 P2 观察项），经 r1→r2→r2b→r2c→r2d 收敛且 r2d 独立复审 PASS 后提交至 `main@7406d25`（详见 `docs/PROGRESS.md` `TX-P1-ACCEPT-001`）。
  - **第 3/4 步实机验收（2026-12-27 00:43–01:06 CST，`main@7406d25` 未提交修复前）**：在 D0 隔离目录（`/tmp/turret-p1-step3/data`）使用干净重编 release 二进制（26,434,128 B，IPC 冒烟 36 命令 PASS）执行，结论 **0 P0 / 0 P1 / 1 P2**（锁屏 DOM 驱动，无像素截图）。第 3 步 Fetch/FF Pull/Merge Pull/Rebase Pull/脏工作区覆盖拒绝 Pull/Push/non-FF 拒推与恢复/Publish/Detached HEAD/远端建跟踪分支/Pull 冲突/斜杠分支不截断，以及第 4 步多仓书签 A/B、A→B→A 切窗、跨仓错误隔离、重启持久化、P1/P2 Diff、根提交 Amend、Clone 成功与取消、单仓身份读取均 PASS。唯一 P2 为 History 引用胶囊 `Ref: feature/remote-only` 约 10px 省略溢出（`175 > 165`），**本轮仅完成样式代码修改与内存/静态验证，真实 WebView `scrollWidth <= clientWidth` 按 `R3-P2-09` 保留为周一解锁后实机待补项**。
  - **`step3b` 补测（2026-12-27 08:37–08:43 CST，`main@7406d25` 未提交修复前）**：在 D0 隔离目录（`/tmp/turret-p1-step3b/data`）复测，结论 **0 P0 / 0 P1 / 0 P2**（锁屏 DOM 驱动，无像素截图）。覆盖通过 `b01`（linked worktree 与主仓独立管理、软链别名先后操作去重与聚焦；未覆盖真正同时并发打开路径别名及 `Init` 失败无假书签）、`b08`（非空目录拒绝保留原文件 SHA-256、无效 URL 清理、`file://` 309 次 0%–100% 进度）与 `b09`（本地身份 `user.name`/`user.email` 修改、清除及跨重启保持，且不污染他仓 `.git/config`）。
  - **本轮纯前端非冻结修复与 R4/R5 定点收口（`main@7406d25` 工作区未提交；状态分层明确）**：不触碰任何冻结文件与 `src-tauri/`：1）**代码已修改 + 定向自动化已验证 + R4 独立复审 CLOSED（待实机复核）**：历史 P1 `C-R1-P1-09`（工具栏按仓库作用域隔离在途锁、防重窗口、handoff、`invocationToken` 与跨仓同步桥回调，全局动作维持全局防重），以及 7 项 R3 P2（`R3-P2-01` 零冲突 Pull 结构化通知透传、`R3-P2-02` 递归解包 `primaryDetails` 零冲突证据、`R3-P2-03` 区分可信零冲突快照与仅引用刷新失败、`R3-P2-04` Continue/Skip 正向冲突快照兼容短提交摘要与本地化诊断、`R3-P2-05` 清理后保留 `pendingRescanConflict` 且外部冲突仓计数一致、`R3-P2-08` 原生菜单订阅解耦快照追踪、`R3-P2-11` 人工异常中文化）；2）**代码已修改 + 定向自动化已验证（待 R5 独立复审与实机复核）**：针对 R4 独立复审 `/tmp/turret-p1-p2fix/r4-codex-review.md` 剩余 7 项 P2 完成 R5 定点收口：`R3-P2-06`（版本守卫延伸至操作终态/冲突标记/通知/切视图，并按冲突操作类型防跨操作复活旧任务）、`R3-P2-07`（通用 `reason: "conflict"` 无快照无明细不接管恢复，统一透传权威快照结构化分类与清洗正文至分支弹窗并剥离 Checkout 覆盖保护「发生冲突」前缀，脱敏原始诊断留存详情区）、`R3-P2-10`（统一进度账本顶部摘要与详细检查点口径及待补清单）、`R4-P2-01`（已确认干净成功 Pull 优先采用结构化证据且排除 diffstat 缩进行误命中冲突）、`R4-P2-02`（整合未成功清洗刷新失败「同步写入已成功」矛盾前缀，写后状态未知等待补偿重扫且失败时经 `failTask` 收口严禁 `completeTask`/`exitCode: 0`）、`R4-P2-03`（解耦 `needsRecovery` 与 `writeSucceeded`，补扫失败保留恢复阻断并在主壳通知与 Working Copy 错误卡片同时保留原始原因与刷新恢复提示）、`R4-P2-04`（Skip/Continue 结合前后步数/HEAD/Index/冲突路径及明确执行失败诊断区分未推进失败与新冲突，保留原冲突任务为 `active_conflict` 并展示实际失败诊断），已通过 `pnpm run check` / `lint` / `test:unit` / `test:ui`；3）**代码已修改，实机像素验证待补**：History 引用胶囊上限调整（216px / 184px）与 1280px 不可压缩控件保护（`R3-P2-09`，尚缺真实 WebView 布局与像素验证，不宣称像素级闭环）。
  - **2026-12-28 M1.1 真机异常与界面细节 6 项优化及第六轮精准收口（基线 `main@dbe1df9`，工作区未提交；仅修第五轮 P2-03 回归与账本/注释尾部，用户决定不跑 codex，尚未真机复测，详见 `docs/PROGRESS.md` `TX-P1-ACCEPT-003`）**：
    - 严守冻结文件零改动、零新增依赖、零新增平台 `#[cfg]` 分支（6/6 对齐）、相对 `HEAD@dbe1df9` 新增 `#[allow(...)]` 净增归零；首轮 6 项优化经一～四轮复审与第五轮修复后，第五轮 codex 独立只读复审（`/tmp/turret-m11-opt/r5/codex-review.md`）裁决 **`CHANGES_REQUESTED`（0 P0 / 0 P1 / 6 P2 + 账本尾部对齐）**——确认 `b06`/`b08`/`UI-2`/第三轮 `P1-01`/第四轮 `P2-02`/`P2-03`/`P2-06` 为 CLOSED，新登记或残余 6 项 P2（`P2-01` 引用确认跨请求/跨 Push 混用、`P2-02` 扫描期间关横幅或换头漏刷引用、`P2-03` 无并发真实补偿成功后 Activity 误报被其他请求接管、`P2-04` 工具栏外层 `min-width: min-content` 固有宽度未证明按 72px 收缩、`P2-05` History 显式 `graphMaxColumnWidth` 绕过 96px 标题保护、`P2-06` Pull IPC 通道初始化失败提前清除告警）。第六轮按用户明确决策仅精准修复第五轮 `P2-03` 回归与账本/注释尾部，其余 5 项边界 P2（第五轮 `P2-01`/`P2-02`/`P2-04`/`P2-05`/`P2-06`）经用户确认暂延：
      1. **`b06`、`b08`、`UI-2` 与六处 FFI 豁免移除（均获独立复审 CLOSED）**：维持既有实现与测试不变，第六轮未修改任何 Rust 代码。Windows 完整目标编译与链接（`SDK_LINKING=DEFERRED_CROSS_HOST`，含 `windows/process_async.rs` 未纳入静态 harness）与 Linux 运行时 PTY 测试尚未验证。
      2. **第六轮精准修复第五轮 `P2-03` 回归与注释/账本尾部对齐**：在 `branch-operation-support.ts`/`refs-loader.ts` 新增仅服务于 P2-03 的可选标记 `deferNonFastForwardRefreshConfirm`（由 `sync-nff-helpers.ts` 单一位置确认补偿引用树恢复，消除加载器返回前提前置位导致的自恢复误判），在 `sync-nff-helpers.ts` 精确区分当前请求自行恢复、其他请求完成恢复与当前请求被更新刷新取代并保留旧代次与迟到失败保护，修正 `sync-nff-helpers.ts:118`「完整落盘可见」注释为“内存 Activity 视图中完整可见，而非持久化落盘”；在 `tests/unit/m11-r5-closures.test.ts` 用真实生产引用加载器组合强化 `normal_recovery` 完整输出断言并补齐并发取代与其他请求提前恢复回归测试；同步收紧 `docs/PROGRESS.md` `UI-1`/`UI-3`/`UI-4` 证据边界与 `TX-P1-ACCEPT-003` 恢复表/唯一启动指令。
    - **自动化门禁记录（严格区分第五轮独立门禁与第六轮实施方自检）**：
      - **第五轮独立门禁（2026-12-28，UTC+8）**：16:01:58–16:04:24 首轮 10/11 通过（前端 unit 505 + contract 24 + ui 150 = 679 passed，平台分支 6/6 & Windows 静态双适配器校验 31/31，`pnpm build` 含既有 Svelte 警告/导入提示/chunk 提示）；第 4 项 `cargo test --offline --locked` 16:02:02–16:02:52 首次 `exit 101`（lib 455 passed / 1 failed：`r1_p2_06_push_porcelain_parser_strictly_distinguishes_nff_from_hooks_and_other_rejections`，单独重跑 3 次通过）、16:09 前完整重跑 631 passed / 0 failed / 1 ignored（未保存独立退出码）、16:10:56–16:11:39 高负载（约 79）下再次 `exit 101`（lib 454 passed / 2 failed：`env_fix` 两项 3 秒超时）、16:15:48–16:19:41 负载回落后干净重跑 `exit 0`（631 passed / 0 failed / 1 ignored）；codex 判定为门禁稳定性问题，间歇失败原因未闭环。
      - **第六轮实施方自检（2026-12-28，仅前端 6 项，未改动 Rust 代码；协调者独立 11 项门禁已于 2026-12-28 16:52–16:59（Asia/Shanghai）独立串行全量通过（11/11 exit=0：Rust 631 passed / 0 failed / 1 ignored，平台分支 354 文件 / 6/6 三元组 / Windows 静态 31/31，前端 unit 506 / contract 24 / ui 150））**：定向单测（3 files / 23 passed）、`pnpm run check`（0 errors / 12 warnings）、`pnpm run lint`（362 src + 85 test，0 violations）、`pnpm run build`（exit 0）、`pnpm run test:unit`（**35 files / 506 passed**）、`pnpm run test:contract`（**3 files / 24 passed**）、`pnpm run test:ui`（**35 files / 150 passed**，前端合计 **680 passed**）均 `exit 0`。
    - **诚实限制**：工作区**未提交**；本次用户决定不跑 codex（不声称本次修复已获 APPROVE 或全部 P2 已关闭，其余 5 项边界 P2 经用户确认暂延）；**Windows 完整目标编译与链接（`SDK_LINKING=DEFERRED_CROSS_HOST`，含 `windows/process_async.rs` 未纳入静态 harness）、Linux 运行时 PTY 测试、真实 WebView 像素与交互验收及 D0 隔离真机复测均尚未完成**；**G-M1.1 仍未通过**，SAFE-3 与 12P 仍不启动。
  - **诚实限制与周一解锁待补齐**：第 3/4 步与 `step3b` 桌面实测均发生在当前未提交前端修改之前，且全程 macOS 处于锁屏态（`screencapture` 全黑、无可用窗口像素截图、单次拉起约 6s 窗口），交互经 `1420` 只读代理注入 DOM 事件驱动（非人工鼠标点击）。待周一屏幕解锁补齐：`R3-P2-09`（History 胶囊真实 `scrollWidth <= clientWidth`、1280px 实际渲染几何、`elementFromPoint()` 与 Push 实机点击链路）、`b01` 真正同时并发打开路径别名与 `Init` 失败无假书签、`b06` 认证/签名/LFS、`b08`/`b09` 剩余子项（限速、取消边界、符号链接调换/外来文件、`commit.gpgSign`、改后提交核验、只读/部分失败）、旧代次 Activity 取消慢传输复现、真实非黑屏窗口截图与人工目视签收。**G-M1.1 仍未通过**，SAFE-3 与 12P 仍不启动。
- **当时的下一步（2026-12-28）**：第六轮独立 11 项门禁已于 2026-12-28 16:52–16:59（Asia/Shanghai）独立串行全量通过（11/11 exit=0：Rust 631 passed / 0 failed / 1 ignored，平台分支 354 文件 / 6/6 三元组 / Windows 静态 31/31，前端 unit 506 / contract 24 / ui 150），红线审计通过；完成提交后再在 D0 隔离桌面环境对 b06/b08/UI-1～UI-4、真实 WebView 像素与交互及 G-M1.1 剩余项执行真机复测、真实非黑屏像素截图与人工目视签收，再综合评估 G-M1.1。SAFE-3 与 12P 仍不启动。
- **已知差别**：直接检出远端引用会分离 HEAD，不等于创建本地跟踪分支。合并确认不提供逐文件预演。先验证是否影响日常任务，再排改动。
- **验收边界**：单测、内存 UI、真实 Git 和桌面结果分开记录。未证明桌面应用数据隔离前，不用普通开发启动代替验收。

## 暂停的写入安全专项

SAFE-2 仍阻塞，暂停 SAFE-3 平台隔离调研。详见[进度账本](../../docs/PROGRESS.md) `TX-SAFE-003` 和[机制验证](../../docs/M1_1_WRITE_SAFETY.md)。以下验收条件保留，不代表专项是当前开发主线。

- **身份配置**：坚持真实目标仓 `git config --local`。不能证明安全时拒写，不用事后覆盖来恢复表面一致；核实真实执行期、字段间外改、目录漂移和失败恢复，正常设置与清除仍须通过 b09。
- **Pull**：完成忽略路径扫描后再核对整合依据，漂移则中止并要求刷新；验证 Merge 和 Rebase 均未启动，不破坏已有工作区和 Index。
- **Clone**：逐项证明本次创建和最终删除对象，无法确认则保留并提示。b08 普通取消无残留，不能改成一律保留。
- **准入**：五项 P0 不豁免，不削弱既有断言。核实旧冻结记录与当前基线后才能派发写入；独立复验与 G-M1.1 累计验收分开，未过门不开 12P。

## 历史验收范围（11C–11D）

以下为当时的核对项，不能据此推断目前仍未关闭的数量。

- **数据保护（高危 P0）**。11B `R2-P0-01`（普通 Fetch 强制 prune）已在 11C 修复；当前未关闭的高危数据风险为：11C `C-R1-P0-01`（非快进 Merge / `--no-ff` / Rebase 覆盖被忽略本地文件）、`C-R1-P0-02`（强制删除缺 `expectedOid` 回退 `git branch -D`）、`C-R2-P0-01`（`update-ref` 删分支缺 `--no-deref` 可能误删本地符号引用目标甚至当前分支），以及 11A `P0-02`（Clone 清理缺可信基线、等长改写、链接调换或进程未确认退出时须保留现场并提示）。
- **11C 与前序重点回归**。复核 11C 重点 P1：`C-R1-P1-04` 前端恢复未清除后端 `needs_recovery`、`C-R1-P1-09` 工具栏按 `actionId` 去重与 Branch 异步关表跨仓污染、`C-R1-P1-13` 外部改上游不推进版本致旧引用误 Publish、`C-R2-P1-01` 普通删除跳过上游判断、`C-R2-P1-02` linked worktree 占用遗漏 Rebase/Bisect、`C-R2-P1-03` 纯 OID 建分支丢自动跟踪、`C-EX-P1-01` Fetch 截断含 `/` 远端名、`C-R1-P1-10` 部分 Pull/Merge 子进程缺隔离环境，以及 `C-R2-P2-01` `expectedOid` 同步共享金样与 TS 负例。去重后 11B 其余未关闭 0 P0 / 10 P1 / 4 P2，`11A.4` 只读样仓核实仍 PENDING。
- **11D**。验证 `CloneDialog`/`CloneProgress`（b01 Clone 界面子项、b08 实时阶段百分比解析、取消清半成品与交付竞争）和 `RepoIdentity` + `repo_get_identity`/`repo_set_identity`（b09 严格通过 `git config --local` 读写清除 `user.name`/`user.email`/`commit.gpgSign`，三目录隔离且零改写宿主 `~/.gitconfig`）。门禁脚本与测试同样禁止只读真实 `bookmarks.json`。
- **后续签收**。11I 端到端集成，再按 [实施计划 §5.2](../../docs/IMPLEMENTATION_PLAN.md) 累计验收 G-M1.1，核对前序回归、U11、Q11、P11 正式采样与跨平台契约。未实测与未通过分别记录。

## 历史记录

以下保留各轮当时的结论。2026-12-24 已批准 `lib.rs`、`platform.rs`、`App.svelte` 随功能修改，不回退；下文 `RES-R1-P1-12` 的待裁定状态已失效。

2026-12-23 核对 [进度账本](../../docs/PROGRESS.md) 的 `TX-11C-001` 与 Git 历史。11C 基线为 `05017ec`（此前合入 `5c9c8ef` MITNC-1.0 许可证与 `05017ec` `.node-version` 切至 `lts-krypton`、`pnpm-workspace.yaml` 放行 esbuild），实现、测试与账本依次为 `f4388e0`、`9a6763c`、`b31794b`、`2c51eda`。本地 11/11 全绿，Rust 504 通过、1 忽略，前端 379 通过；Codex R2 终验 FAIL，余 3 P0 / 12 P1 / 5 P2（11B 残余 21 项关闭 5 项、1 项与 11C 重叠，余 0 P0 / 10 P1 / 4 P2；11A `P0-02` 仍 OPEN），按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3。

2026-12-23 完成 11D（Clone 弹窗与进度、单仓身份面板、后端 `git config --local` 读写与测试隔离接线、b08–b09 验收）小步提交（`2d7adaf`、`8639195`、`9b703a7`、`9857e6f`）与账本结算（`TX-11D-001`）。本地 11/11 全绿，Rust 519 通过 / 0 失败 / 1 忽略，前端 405 通过（unit 337 + contract 21 + ui 47）；Codex R2 终验 FAIL，R1 19 项 7 FIXED / 12 PARTIAL，余 1 P0（D-R2-P0-01）/ 11 P1（7 高优）/ 6 P2，11C 残余 3 P0 与 11A `P0-02` 仍 OPEN，按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3，下一步进入 11I 与 G-M1.1。

2026-12-23 完成 11I（端到端集成验收与 G-M1.1 前序收口：Clone 中断后同源重克与登记、并发双仓单仓身份与提交、分支浏览/Checkout/Amend/Publish、两种 Pull 与冲突恢复、多窗焦点与前台认证，并收敛 11D R2 指定残余）小步提交（`9243831` 后端、`036824b` 前端、`c87cf7a` 测试）与账本结算（`TX-11I-001`）。本地 11/11 全绿，Rust 531 通过 / 0 失败 / 1 忽略，前端 407 通过（unit 337 + contract 21 + ui 49）；Codex R2 终验 FAIL，R1 16 项 5 FIXED / 11 PARTIAL，余 1 P0（`I-R2-P0-01` 身份配置实际写入期间目标归属）/ 15 P1（11 高优）/ 4 P2，其中 `I-R2-P1-07`/`08`/`09`/`11` 为删除或放宽既有断言的断言保护违规；11D 残余 `D-R2-P0-01`、`D-R2-P1-01`、`D-R2-P1-06` 仍部分关闭，11C 残余 3 P0 与 11A `P0-02` 仍 OPEN；按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3。G-M1.1 未通过，后续处理待灰宝裁决，不进入 12P。

2026-12-23 完成登记剩余问题修复（M1.1 登记残余收敛：11I R2 残余 1 P0 / 15 P1 / 4 P2、断言保护恢复、11D 仍部分关闭残余及历史 11C 3 项 P0 与 11A-P0-02）小步提交（`aaa3cf8` 后端、`f2a3670` 前端、`7311d5a` 测试）与账本结算（`TX-RES-001`）。本地 11/11 全绿（沿用 18:31–18:35 独立门禁，收口前核对工作区与门禁前快照一致），Rust 549 通过 / 0 失败 / 1 忽略，前端 412 通过（unit 337 + contract 21 + ui 54）；Codex R2 终验 FAIL，R1 22 项已关闭 2 / 部分关闭 18 / 未关闭 2，余 3 P0（`RES-R2-P0-01` 真实身份配置由 Rust 直接发布并替换真实 config，含 Q11 红线违规；`RES-R2-P0-02` Pull 与合并的忽略文件保护仍有遗漏；`RES-R2-P0-03` Clone 清理仍可删除归属不明确的外来文件）/ 15 P1（13 高优，含 `RES-R2-P1-11` Windows 编译与 x64 结构布局错误、`RES-R2-P1-12` hook 断言失败可能被吞掉、`RES-R2-P1-13` 新增平台提前返回）/ 5 P2；冻结争议 `RES-R1-P1-12`（lib.rs、platform.rs、App.svelte）仍待灰宝裁定，Codex 认为即使批准也不改变 FAIL；11D 其余登记残余维持历史登记，C-R1-P0-01 与 11A-P0-02 的关联问题仍列为 P0；按两轮上限记 `CAPPED_R2_COMMITTED`，不开 R3。G-M1.1 未通过、未启动，后续处理待灰宝裁决，不进入 12P。
