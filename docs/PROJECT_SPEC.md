# Turret 产品规格与技术约定

Turret 是面向 macOS 14+（Apple Silicon / Intel）和 Windows 10/11 的免费桌面 Git 客户端，专注于分支管理和代码合并，不内置 Issue 或 PR 审批系统。

## 1. 第一阶段目标

**让日常分支工作不必在 Tower、终端和 Turret 之间来回切换。** 以覆盖 Tower 约 80% 的常用功能为方向，优先做完整、高频的操作，不追求逐项复制菜单。AI 提交说明可选，未配置 AI 也能完成整个流程。

最重要的场景是：在已有仓库从 `main` 创建 `feature/login`，检查并提交指定改动，切回 `main`，把 `feature/login` 合入 `main`，检查合并结果并推送。遇到冲突时，用户能选择解决后继续，或中止并找回操作前的状态。

- **方向始终明确**：正在浏览哪个引用、工作区在哪个分支、将改动哪个分支，是三个独立问题。合并确认要能读成“把 A 合入当前分支 B”；变基则是“把当前分支 B 的提交重放到 A 上”。
- **结果可以核对**：用历史、父提交、文件差异和远端跟踪状态解释结果。拒绝、取消、冲突不是成功；有未提交改动时不隐式清理、暂存或强制切换。
- **以真实使用验收**：按[实施计划](IMPLEMENTATION_PLAN.md#第一阶段验收顺序)逐项记录桌面结果和 Git 结果。80% 不是当前完成度，也不是允许跳过 20% 测试。在确定常用任务清单和使用频率前，只报告哪些任务已实测通过、哪些仍受阻。分支、合并和冲突恢复必须分别通过。

---

## 2. 交互与功能范围

### 2.1 对标 Tower 的经典窗口、快捷键与三栏联动逻辑

参考 Tower 的分支导航和三栏工作台。除 AI 提交说明外，交互拿不准时在专用测试仓中核对本机 Tower，记录版本、焦点、按键、画面和 Git 结果；不靠猜测补齐。以下描述目标，不表示已全部实现，当前交付状态见[进度账本](PROGRESS.md)。

- **多仓库组织（Bookmarks 启动台 + 单仓单窗口聚焦 + 快速切换）**
  - **Bookmarks（仓库书签管理器）**：支持按文件夹（Folders）分类组织本地仓库，直观展示每个仓库的当前分支、未提交变更标记与远程同步差值（`↑/↓` 及上次 Fetch 时间）；支持一键 Clone、添加本地仓库或初始化新仓库。
  - **切换与多窗口一致性**：支持同时在独立窗口打开不同仓库（macOS 天然兼容系统级合并窗口标签页）；若尝试打开一个**已处于打开状态的仓库**，默认直接激活并聚焦该已有窗口，从根源避免同工作区多窗口并发互搏。
  - **工作台布局持久化与系统原生菜单**：自动持久化窗口尺寸、屏幕坐标及左/中/右三栏（含 `Working Copy` 内提交面板与变更列表上下分割线）拖拽后的宽度/高度比例，重开应用或切回仓库时原样恢复；完整绑定 macOS Menu Bar 与 Windows 原生系统菜单动作。
  - **双端快捷键**（Quick Actions 属于后续增强）：
    - 快速切仓库（Open Quickly）：macOS `Cmd + Shift + O` / Windows `Ctrl + O`
    - 全局快捷动作（Quick Actions）：macOS `Cmd + Shift + A` / Windows `Alt + Shift + A`
    - 全部暂存（Stage All）：macOS `Cmd + Shift + E` / Windows `Ctrl + Shift + A`
    - 焦点优先级：当任何文本输入框聚焦时，`Cmd/Ctrl + Z` 必须优先执行原生文本编辑撤销，绝不误触仓库级操作回滚。
- **仓库内经典三栏联动（左栏导航决定中、右栏上下文）**
  - **左栏（Sidebar）**：优先展示 `Working Copy`、`History`、本地 `BRANCHES` 和 `REMOTES`。分支按 `/` 组织，区分当前分支、浏览选中项和上游差值。`Stashes`、`TAGS`、`SUBMODULES` 按实际交付能力开放。
  - **分支点击语义**：**单击**左栏分支/标签仅在中栏浏览该引用的 `History`（不改变当前 `HEAD`）；**双击**或右键选择 `Checkout` 才执行检出切换。
  - **场景 A —— 选中 `Working Copy`**：中栏呈现 **仓库状态横幅 / 提交编写面板（Commit Composer）+ 变更文件列表**（支持目录树/扁平视图切换，文件左侧配全选/半选态暂存复选框）；右栏展示当前选中文件的可交互 Diff。
  - **场景 B —— 选中 `History` / 分支 / 标签**：中栏显示提交历史，右栏显示说明、作者、SHA、父提交、文件和 Diff。合并提交可按不同父提交看变化。第一阶段需要看清分叉与合并关系；完整彩色拓扑、过滤和 Blame 的工程排期见 §6。

---

### 2.2 第一阶段：分支与合并优先

| 用户要做的事 | 必须能看懂并完成的操作 |
|---|---|
| 管理分支 | 找到当前、本地和远端跟踪分支；从指定起点创建、切换、重命名和安全删除本地分支。能从远端分支建立本地跟踪分支、发布新分支。删除前说清对象与未合并风险，本地删除不等于远端删除。 |
| 合并和变基 | 选中来源，确认当前目标与策略。区分快进、产生合并提交、已是最新和冲突；Rebase 单独确认，说明哪条分支的提交会改写，不自动强推。 |
| 处理冲突 | Working Copy 显示进行中的操作、冲突文件和可用动作。用户可在编辑器中解决，回到客户端检查、暂存并 Continue，或选择 Abort。Merge 不提供 Skip；其他操作仅在 Git 支持时提供。未解决时不得误报完成。 |
| 查看历史与提交 | 看清分支指向、父子关系和每次提交改了什么；分清已暂存与未暂存，按文件选择提交范围，支持普通 Commit 和 Amend。 |
| 同步与发布 | 理解上游、领先与落后，区分 Fetch、Pull、Push 和首次 Publish。远端拒绝要说明原因、刷新状态，不能改成强推。远端引用检出与建立本地跟踪分支必须明确区分。 |
| 管理仓库 | 打开、收藏、切换已有仓库；Clone 支持进度和安全取消。先用已有仓库验分支流程，不能用这条路径代替 Clone 验收。 |

**异常状态**：空仓库要能首次提交；分离头要有常驻提示，并能从当前提交创建分支。区分 Merge / Rebase / Cherry-pick / Revert 进行中与独立冲突，不给独立冲突提供虚假的流程操作。能继续已有操作不等于已经提供发起该操作的入口。

### 2.3 各功能的详细约束

以下保留实现和验收细节，按 §6 排期。未交付的增强功能不是当前分支任务的前置条件；已有功能的防丢失和错误处理要求不变。

- **工作区与 Diff**（先文件级操作，Split、Hunk 和文件菜单后续补齐）
  - **Unified / Split 与双 Diff 模型**：右栏支持一键切换 **Unified（上下）** 与 **Split（左右对齐）** 视图。针对部分暂存（`-` 半选态）文件，明确支持切换查看 **`Unstaged`（`Index → Working Tree`，可执行 Stage / Discard）** 与 **`Staged`（`HEAD → Index`，可执行 Unstage）**，确保用户始终精准知晓即将提交的内容。支持 `Ignore Whitespace` 展示开关（开启期间禁用局部 Hunk/Line Patch 写入以防行偏移失败）。
  - **图片与元数据可视化 Diff**：常见图片格式（PNG / JPG / SVG / WebP / GIF / ICO）变更时在右栏直观预览新旧图片对比（并排或切换检视）并展示尺寸与体积变化；纯文件权限变更（如 `100644 ↔ 100755`）或无内容修改的纯重命名清晰呈现元数据变更卡片，而非笼统降级为不可读二进制摘要。
  - **文件级与块级（Hunk）操作**：左侧复选框或 `Space` 键一键 Stage / Unstage 文件；右侧 Diff 每个 Hunk 头部提供 `Stage` / `Unstage` / `Discard` 按钮。
  - **文件右键菜单**：`Discard Local Changes`（附明确确认框，未追踪文件移入系统废纸篓）、**`Ignore`（一键追加至 `.gitignore`，支持精确路径、扩展名或目录，若文件已被追踪则提示需先移除追踪）**、复制相对/绝对路径、在 Finder / Explorer 中显示、用外部编辑器打开。
- **手写提交与可选 AI 草稿**
  - **提交表单细节**：拆分 **Subject（首行标题，带 50/72 字符提示但不强制截断）** 与 **Body（详细正文）**；内置 **`Amend`（修正上次提交）** 开关（勾选回填上次信息且支持无新暂存仅改说明，取消勾选恢复原草稿；若当前 `HEAD` 已推送至远端，仅展示客观风险提示而不拦截）。
  - **可选的 AI 生成 Commit Message**：
    - 在提交面板提供「AI 生成」按钮与快捷键（`Cmd/Ctrl + Shift + G`），通过 **OpenAI 兼容 HTTP 接口** 流式填入 Subject 与 Body，支持随时中止、重新生成或手动编辑。
    - 设置页完全开放给用户自主配置：`Base URL`、`API Key`、`Model`、**自定义 System Prompt**、单次上下文字符预算上限，以及是否附带当前仓库近期 `git log` 标题作为风格参考的开关。
  - **Git Hooks 可视化反馈**：执行本地 Git Hooks 时显示运行状态；若钩子报错失败，**完整保留已填写的 Commit Message** 并重新刷新真实 Index 状态，弹出终端 `stderr` 错误日志面板（提供 `--no-verify` 跳过钩子勾选项并如实标注可跳过范围）。
- **同步和分支操作**（Stash、受保护强推、历史写操作与完整 Remotes / Tags 管理后续补齐）
  - 顶部工具栏提供 `Fetch`、`Pull`（可选 Merge 或 **`Pull --rebase`**）、`Push`（可选 **`Force Push with Lease`**，底层绑定用户确认时的远端预期 OID `--force-with-lease=<ref>:<expected_oid>`，防止被后台 Fetch 静默冲掉保护）、新建分支、快速 Stash 及活动状态指示器。
  - 支持分支 Checkout、新建、重命名、删除、无 Upstream 时引导 Publish、Merge、Rebase；支持 Stash 创建（可选 **`Include Untracked Files (-u)`**）、Diff 预览、Apply / Pop / Drop；支持历史提交右键 **Checkout、新建分支/Tag、Revert Commit、Reset HEAD（Soft / Mixed / Hard 附明确说明）、复制 SHA**。
  - **`REMOTES` 完整管理**：支持左栏右键或设置中添加远程仓库（Add Remote）、编辑 Fetch/Push URL、重命名（Rename）、删除（Delete）及一键清理失效远程追踪引用（`Prune`）。
  - **`TAGS` 完整管理**：支持新建轻量标签与附注标签（Annotated Tag，兼容 GPG/SSH 签名）、检出标签、删除本地标签、删除远程标签及推送单个或全部标签（`Push Tags`）。
- **零侵入复用本地 Git 环境与单仓库身份配置**
  - 直接读取并遵循系统现有的 `.gitconfig`、SSH Agent 密钥、GPG/SSH Commit 签名、Git LFS 以及本地 Git Hooks；支持在仓库设置中查看并单独配置当前仓库级（`.git/config` 标准字段）的 `user.name`、`user.email` 与签名开关，便于区分工作仓与个人开源仓身份（通过 `git config --local` 读写标准 Git 配置，严禁在用户的代码仓库工作区目录内生成任何客户端私有配置文件）。

### 2.4 第二优先级：减少重复操作

优先补分支间 Diff、Stash 和历史操作。冲突文件可从客户端直接唤起外部编辑器；这不要求先做内置冲突向导。

- **行级精准暂存（Line-level Staging & Discarding）**
  - 在右侧 Diff 视图直接点击或鼠标拖选单行/多行行号区，即时执行 `Stage Lines` / `Unstage Lines` / `Discard Lines`，底层动态构造内存 Patch 完成精准行级操作。
- **直觉式跨栏拖拽交互**
  - **分支拖至分支**：弹出确认菜单（清晰指明源分支与目标分支方向）选择 **Merge** 或 **Rebase**。
  - **本地分支拖至 Remotes**：快速 Publish 发布远程分支并建立 Upstream 追踪。
  - **远程分支拖至本地 `BRANCHES`**：自动 Checkout 并在本地创建同名追踪分支。
  - **Commit 节点拖至分支**：自动对该分支触发 **Cherry-pick**。
  - **变更与 Stashes 互拖**：将 `Working Copy` 拖入左侧 `Stashes` 快速创建贮藏；将某条 Stash 拖回 `Working Copy` 快速 Apply。

### 2.5 暂缓：高级功能

- **分级撤销（`Cmd + Z` / `Ctrl + Z`）**
  - 按操作类型提供可预期的本地撤销能力：对 Commit / Amend / Merge / Reset / 切分支 / 删分支 / Drop Stash 等操作记录前置引用与暂存快照；对 `Discard` 保存受影响文件内容的反向恢复数据。执行撤销前校验工作区是否发生外部二次修改，若存在冲突则展示恢复预览供用户抉择，绝不静默覆盖新改动。
- **无感协同与历史检索（Auto-Stash / Background Fetch / Filter Bar）**
  - 后台定时静默 Fetch（可开关及配置间隔），在左栏分支树与 Bookmarks 实时刷新 `↑/↓` 计数。
  - 当工作区存在未提交改动且尝试切分支或 Pull 时，提供可选的 **Auto-Stash（自动贮藏并在操作后恢复）** 快捷勾选项。
  - 在 Commit History 顶部提供 **多维即时过滤栏**（按提交信息、SHA、作者、文件路径过滤），并支持右键查看 **单文件变更历史（File History）与 Blame**。
- **可视化交互变基（Interactive Rebase）**
  - 在中栏未推送（Unpushed）的 Commit 历史列表中，直接通过鼠标上下拖拽调整顺序；拖叠至另一条 Commit 上触发 **Squash / Fixup**；右键快速 **Reword**、**Edit** 或 **Drop** 历史节点。
- **向导式冲突解决面板（Conflict Wizard）**
  - 冲突文件右侧提供可视化冲突引导卡片，屏蔽原始 `<<<<<<<` 文本标记：因 Rebase 与普通 Merge 下 Git `Ours / Theirs` 指向相反，界面统一**动态展示具体分支名与提交来源说明**，支持文件级或区块级一键采用单侧，或一键唤起 VS Code、Cursor、Sublime Merge 等外部三方合并工具。
- **全局快捷动作面板（Quick Actions）与子模块进阶管理**
  - 唤起类 Tower Quick Actions 悬浮指令框，输入关键字极速切分支、搜 Commit、触发同步或打开设置。
  - 完善 `SUBMODULES` 的添加、初始化更新、版本检视，以及 Bookmarks 文件夹拖拽分组管理。

---

## 3. 跨平台技术架构方案

锁定 **Tauri v2 + Rust 读写分离引擎 + Svelte 5** 架构，兼顾双端原生级响应与代码可维护性。

### 3.1 当前技术栈

| 架构层级 | 技术选型 | 职责与边界 |
| :--- | :--- | :--- |
| **桌面应用容器** | **Tauri v2** | 复用系统原生 WebView（macOS `WKWebView` / Windows `WebView2`），轻量精悍，原生支持多窗口聚焦控制、系统菜单与快捷键。 |
| **前端视图框架** | **Svelte 5 (Runes) + TypeScript** | 通过 store 和 IPC 消费带版本的仓库状态，统一菜单、快捷键和按钮的可用条件。 |
| **虚拟列表与代码高亮** | **`@tanstack/svelte-virtual` + `Shiki`** | 默认等高虚拟行渲染，后续 Split 视图左右共用同一份对齐行模型；`Shiki` 置于 Web Worker 按需加载语言并保留跨行语法状态（Grammar State）。 |
| **后端读引擎** | **Rust 文件系统探测 + 只读系统 Git** | 读取工作区、引用、历史与差异；路径原始字节与显示文本分开。 |
| **后端写引擎** | **Rust 异步调用系统 `git` CLI** | 执行 Commit、Push、Pull、Merge、Rebase 等写操作时通过独立参数调用本机 `git`（严禁拼接 Shell 字符串），兼容系统 SSH Agent、GPG/SSH 签名、Windows GCM 与 Hooks。 |
| **文件监听** | **Rust 标准库与 Tokio** | 定向探测、防抖并触发重扫，不从单次文件事件推断 Git 状态。 |
| **AI 客户端与凭据** | **Rust、系统 `curl` 与系统凭据库** | HTTP 走标准库，HTTPS 调用系统 `curl`；按需获取凭据，SSE 通过 Tauri Channel 传递。 |

### 3.2 桌面交互约束（拖拽按后续排期）

1. **自绘指针拖拽替代 HTML5 原生 Drag & Drop**
   - 禁用浏览器默认 HTML5 Drag API，基于原生 **`Pointer Events` + Svelte 5 Runes** 自研轻量拖拽层，统一绘制跟随指针的半透明幽灵标签与目标高亮框，确保双端跨栏拖拽体验一致。
2. **接管桌面级焦点链与系统行为裁剪**
   - 全局屏蔽浏览器默认右键菜单、橡皮筋回弹（Overscroll）及控件区文本误选（`user-select: none`，仅对代码 Diff 文本、Commit 详情与输入框开放复制）。
   - 建立左/中/右三栏键盘焦点流转：支持 `↑/↓` 快速连续翻阅 Commit 实时刷新右侧 Diff，暂存当前文件后尽量保持列表选中位置与滚动锚点不变。
3. **大体积 Diff 分块切片保护（防 IPC 与渲染阻塞）**
   - 同时按 **行数、总字节数与单行超长字符数** 设定阈值（如超 3,000 行或单行压缩产物/锁文件），Rust 后端默认仅返回统计摘要，前端默认折叠并支持按 Hunk 手动展开，严禁一次性向 IPC 塞入巨型负载。
4. **原生级上下文菜单与非阻塞进度反馈**
   - 本地暂存操作即时响应；耗时操作（Fetch / Push / Hook 执行）在顶部工具栏活动区展示非阻塞状态，支持查看实时输出或取消（取消时清理整棵子进程树并重扫仓库状态）。

### 3.3 仓库一致性与跨平台约束

- **全局仓库注册表与写前一致性校验**
  - Rust 进程按规范化 Git 目录路径维护单例仓库句柄与串行写队列（耗时 AI 请求与前端高亮绝不占用仓库写锁）；外部进程持有 `index.lock` 时友好提示重试，绝不擅自删除锁文件。
  - **严格读写隔离**：只读探测不隐式更新 Index。每次写操作结束后，无论成功、失败或取消，都重新读取真实 Index 与 `HEAD`，按仓库、会话和状态版本丢弃过期结果。
  - **安全的 Patch 写入**：块级与行级操作统一由 `patcher.rs` 保留原文件字节特征（路径、末尾换行标记、`LF/CRLF`）拼装标准 Patch，写入前复核源文件未发生外部变动，统一通过 `git apply --cached` / `git apply --reverse` 执行；若文件已被外部 IDE 修改则拒绝强打并自动刷新最新 Diff，严禁静默退化为整文件覆盖。
- **稳健的文件监听策略**
  - `.git/` 下定向监听 `HEAD`、`index`、`packed-refs`、`refs/` 以及 `MERGE_HEAD`、`REBASE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`rebase-merge`、`rebase-apply`、`sequencer` 等进行中目录，**避开 `.git/objects/`**。
  - 工作区跳过 `node_modules`、`target` 等未追踪巨型目录以防事件风暴，但所有文件变动仅作为刷新触发信号，最终状态一律以 Git 重新扫描为准（确保已被追踪的忽略文件修改同样不漏检），并配合窗口 `onFocus` 校验与手动刷新入口兜底。
- **跨平台环境与前后台认证分离（macOS vs Windows）**
  - **macOS `PATH` 非阻塞补齐**：首帧先使用可用的常见路径，后台异步提取登录 Shell 的 `PATH` 等必要环境变量，避免启动脚本拖慢冷启动。
  - **Windows 静默子进程**：调用 `git.exe` 统一附加 `CREATE_NO_WINDOW` (`0x08000000`) 消除黑框闪烁。
  - **前后台认证策略分离**：**后台静默 Fetch** 强制注入 `GIT_TERMINAL_PROMPT=0` 非交互策略，认证失败仅静默标记不挂起；**用户主动触发的前台 Push / Pull / Commit** 保留合法的系统 SSH Askpass、Windows GCM 与 GPG/SSH 签名交互弹窗。
  - **Keychain 按需读取**：固定应用凭据 Service 标识，设置页仅标识“已配置”且绝不向前端回传完整明文 Key；仅在首次实际触发 AI 生成时读取 Keychain 并在 Rust 进程内存短期缓存，避免 macOS 开发调试期间频繁弹窗索权。

### 3.4 AI Commit 上下文规范、流式竞态与确定性解析

1. **严格对齐真实提交范围**：
   - AI 上下文始终与用户**即将提交的 Index 内容**严格一致（普通提交取 `HEAD → Index`，`Unborn HEAD` 首次提交对比空树，`Amend` 模式取 `HEAD~1 → Index`，重命名/删除/二进制文件如实标注变更类型与路径）。暂存区为空时提示先暂存（或提供“暂存全部并生成”快捷动作）。
   - **尊重开发者选择权**：不设硬编码敏感文件名黑名单过滤，完全遵循用户已暂存的真实内容；仅对二进制文件及超出用户配置字符预算的超大 Diff（如锁文件）做 `--stat` 摘要化与 Hunk 均衡截断。
2. **流式取消与防覆盖竞态保护**：
   - 每次请求绑定唯一 `request_id + repo_id + index_version`，规范化处理 `Base URL` 尾部 `/` 与 `/v1` 拼接，设置连接与流式空闲超时。
   - 一旦用户手动敲击键盘编辑提交框、点击停止、切换 `Amend`、修改暂存区或切换仓库，立即 `abort` 底层 Rust HTTP 请求并忽略残余事件，失败或中止时完整保留原有草稿。
3. **确定性流式解析**：
   - 按标准 SSE 帧拼接跨分块 UTF-8 文本，仅剥离模型可能包裹在最外层的 Markdown 代码块围栏（如 ```` ```gitcommit ````），将**第一条非空行**填入 `Subject`，**其余段落**原样保留在 `Body`。

---

## 4. 非功能性性能目标与验收口径

以包含 **10,000+ 次历史提交、500+ 个工作区变更文件** 的中大型仓库作为实测基准（以下为工程优化目标，待双端原型跑通后结合 Rust 主进程 + WebView 总开销固化回归基线）：

- **冷启动响应**：首帧窗口渲染并呈现上次仓库工作区（或 Bookmarks）可交互状态目标 `< 500ms`。
- **外部修改感知**：外部 IDE 单文件保存后切回 Turret，防抖重扫并刷新列表与 Diff 目标 `< 200ms`。
- **大列表滚动流畅度**：10,000 条带彩色分支拓扑线的 Commit 历史快速滚动，保持原生刷新率（60Hz / 120Hz）无白屏跳动。
- **AI 本地预处理耗时**：点击生成后本地 Index Diff 提取与预算裁剪 `< 50ms`，首 Token 到达后即时流式上屏。
- **常驻内存与包体积**：单仓库空闲常驻总内存（Rust + WebView）目标控制在 `80MB ~ 150MB` 量级，安装包保持 Tauri 原生约 10MB 级轻量优势。

---

## 5. 工程目录结构规范

下图按职责列出现有模块和后续规划位置，不是已实现文件清单。当前入口与依赖见[根 README](../README.md)。

```text
turret/
├── docs/
│   ├── PROJECT_SPEC.md          # 项目需求与技术架构规范文档
│   ├── IMPLEMENTATION_PLAN.md   # 多子代理分波次实施计划与硬性门禁规范
│   └── PROGRESS.md              # 长任务运行期由主协调代理维护的磁盘进度账本
├── package.json                 # 前端依赖与构建脚本 (Svelte 5 + Vite + TypeScript)
├── src/                         # 前端界面层
│   ├── components/
│   │   ├── bookmarks/           # 仓库书签启动台、文件夹分组、Clone 进度与 Open Quickly 切换框
│   │   ├── toolbar/             # 顶部工具栏 (Fetch/Pull/Push/Branch/Stash/活动任务指示器)
│   │   ├── sidebar/             # 左栏：WORKSPACE / BRANCHES / REMOTES(含管理弹窗) / TAGS(含管理弹窗) / SUBMODULES
│   │   ├── working-copy/        # 中栏A：仓库异常状态横幅 + Commit 表单(含 Amend & AI) + 文件列表
│   │   ├── commit-list/         # 中栏B：虚拟滚动历史列表 + 拓扑图 + 过滤栏 + Blame/File History + 交互变基视图
│   │   ├── stash-view/          # 中栏C & 右栏联动：Stash 列表与 Stash Diff 检视
│   │   ├── diff-viewer/         # 右栏：双基准 Unified/Split 文本 Diff、图片/元数据对比、块/行暂存与 Shiki Worker
│   │   ├── conflict-wizard/     # M3 内置可视化冲突解决卡片与外部 Merge Tool 桥接
│   │   ├── quick-actions/       # 全局指令面板与 Pointer Events 拖拽幽灵浮层
│   │   └── settings/            # 偏好设置 (全局与单仓库 Git 身份/路径、外部工具、AI 接口/Prompt/上下文预算开关)
│   ├── stores/                  # 基于 Svelte 5 Runes (.svelte.ts) 的版本化仓库状态、焦点链与快捷键
│   └── lib/ipc.ts               # 类型安全的 Tauri Commands & 流式请求(带 request_id)封装
└── src-tauri/                   # Rust 核心引擎层
    ├── Cargo.toml               # Rust 依赖与版本约束，实际版本见 Cargo.lock
    └── src/
        ├── main.rs              # 应用入口、单仓单窗口聚焦管理与原生菜单初始化
        ├── env_fix.rs           # macOS 异步 Shell PATH 提取、Windows CREATE_NO_WINDOW 与进程树管理
        ├── repo_manager.rs      # 全局仓库句柄注册表、串行写锁队列与状态版本号广播
        ├── watcher.rs           # 定向探测 Git 与工作区变化，防抖触发重扫
        ├── undo_stack.rs        # Cmd/Ctrl+Z 分级撤销栈（引用快照 + Discard 恢复数据 + 冲突校验）
        ├── ai/
        │   ├── client.rs        # OpenAI 兼容 SSE 流式客户端、取消控制与 Markdown Fence 解析器
        │   ├── context.rs       # Index Diff 提取(含 Unborn/Amend)、体积预算截断与可选 Log 组装
        │   └── keychain.rs      # 基于系统 Keychain / Credential Manager 的按需读取与内存缓存
        └── git/
            ├── state.rs         # 仓库状态机识别 (Normal/Unborn/Detached/Merge/Rebase/CherryPick/Revert)
            ├── reader.rs        # 只读系统 Git、历史与双基准 Diff
            ├── patcher.rs       # 写前校验与 Hunk/Line 级内存 Unified Patch 构造器
            └── cli_writer.rs    # 参数化调用系统 git 执行写操作、捕获 Hook 输出与安全强推保护
```

---

## 6. 交付顺序与工程里程碑

**第一阶段按用户任务排序，不按模块数量排序。** 先在已有仓库完成一次正常合并，再验证冲突恢复与变基，最后串起远端同步和多仓使用。历史关系与文件差异贯穿这些操作。具体步骤和验收口径见[实施计划](IMPLEMENTATION_PLAN.md#第一阶段验收顺序)。

| 优先级 | 范围 | 工程对应关系 |
|---|---|---|
| 当前：日常分支工作 | §2.2 的六类任务。先验已有入口，修复阻塞日常操作的问题，补齐分支关系展示和跟踪语义。 | 主要利用 M1.0、M1.1。基础提交关系是产品目标；完整拓扑原列 M2，提前实施需单独确认工程范围。 |
| 其次：操作效率 | 分支间 Diff、Stash、Cherry-pick、Revert、Reset、局部暂存、Tag 管理、拖拽合并、快捷键和右键效率、可选 AI 打磨。 | 沿用已有入口；新增部分主要在 M1.2、M2。已有 AI 不移除，也不作为日常使用前提。 |
| 后续：高级体验 | 多级撤销、后台同步、交互变基、内置冲突向导、子模块和跨端分发等。 | 保留 M2、M3 要求，不自动开工。 |

产品取舍不等于工程放行。已有的写入风险仍按[专项记录](M1_1_WRITE_SAFETY.md)管理；影响分支或合并的风险直接进入当前验收，其他专项不占用这条主线。任何数据丢失、静默覆盖或错误成功提示都阻止相关场景通过。
