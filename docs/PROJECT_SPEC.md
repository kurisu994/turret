# Turret 项目需求与技术架构规范 (PRD & Tech Spec)

- **项目代号**：Turret
- **目标平台**：macOS 14+ (Apple Silicon / Intel) & Windows 10/11
- **开源/商业定位**：免费（或开源）、无订阅绑架的高性能跨平台图形化 Git 客户端
- **核心设计哲学**：
  1. **专注核心手感**：摒弃臃肿的团队协作周边（如内置 Issue / PR 审批流），100% 对标并复刻 **Tower 经典的直觉化操作心智、细颗粒度暂存体验与可预期性**，并在提交流程中原生融合 **轻量化 AI Commit Message 生成**。
  2. **纯粹工具定位**：忠实呈现 Git 底层真实状态，不植入自作主张的“保姆式”限制或硬编码业务规则（如不按文件名黑名单暗自过滤用户已暂存的内容、不硬性封锁合法的高阶 Git 操作），仅提供客观状态提示，把最终选择权完整交给开发者。
  3. **实机求证基准（Computer Use）**：除 AI Commit Message 模块外，其余功能逻辑、界面布局、菜单层级、快捷键与异常边界状态一律以 **Tower** 真实表现为准。开发与评审过程中凡有需求疑问或交互细节拿不准之处，Agent 应调用自身宿主支持的 **Computer Use** 能力实际操作并查看本机已安装的 Tower 客户端来核实，不凭空猜测或自行编造交互。

---

## 1. 立项背景与核心痛点

1. **现有商业标杆订阅昂贵**：Tower 的交互逻辑与操作手感是图形化 Git 客户端的行业标杆，但长期按年订阅的成本较高。
2. **传统免费工具体验割裂**：
   - Electron 系工具（如 GitHub Desktop）过度简化并隐藏底层拓扑，或在大仓库下内存占用偏高；
   - 老牌免费工具（如 Sourcetree）在大型仓库中响应迟缓，且跨平台界面与交互逻辑不够现代紧凑；
   - 纯原生轻量工具（如 GitUp）仅限 macOS，无法满足在 macOS 与 Windows 双平台间无缝切换并保持统一肌肉记忆的需求。
3. **项目预期**：打造一款轻量精悍、冷启动极速响应、在 Mac 与 Windows 上都能完美还原 Tower 顺滑手感，且内置顺手 AI 提交说明生成的日常主力 Git 客户端。

---

## 2. Tower 核心心智模型与功能需求分级

### 2.1 对标 Tower 的经典窗口、快捷键与三栏联动逻辑

Turret 完全沿用 Tower 经过长期验证的导航与视图联动模型，不自造生硬的新交互概念：

- **多仓库组织（Bookmarks 启动台 + 单仓单窗口聚焦 + 快速切换）**
  - **Bookmarks（仓库书签管理器）**：支持按文件夹（Folders）分类组织本地仓库，直观展示每个仓库的当前分支、未提交变更标记与远程同步差值（`↑/↓` 及上次 Fetch 时间）；支持一键 Clone、添加本地仓库或初始化新仓库。
  - **切换与多窗口一致性**：支持同时在独立窗口打开不同仓库（macOS 天然兼容系统级合并窗口标签页）；若尝试打开一个**已处于打开状态的仓库**，默认直接激活并聚焦该已有窗口，从根源避免同工作区多窗口并发互搏。
  - **工作台布局持久化与系统原生菜单**：自动持久化窗口尺寸、屏幕坐标及左/中/右三栏（含 `Working Copy` 内提交面板与变更列表上下分割线）拖拽后的宽度/高度比例，重开应用或切回仓库时原样恢复；完整绑定 macOS Menu Bar 与 Windows 原生系统菜单动作。
  - **双端快捷键对齐官方 Tower**：
    - 快速切仓库（Open Quickly）：macOS `Cmd + Shift + O` / Windows `Ctrl + O`
    - 全局快捷动作（Quick Actions）：macOS `Cmd + Shift + A` / Windows `Alt + Shift + A`
    - 全部暂存（Stage All）：macOS `Cmd + Shift + E` / Windows `Ctrl + Shift + A`
    - 焦点优先级：当任何文本输入框聚焦时，`Cmd/Ctrl + Z` 必须优先执行原生文本编辑撤销，绝不误触仓库级操作回滚。
- **仓库内经典三栏联动（左栏导航决定中、右栏上下文）**
  - **左栏（Sidebar 分区导航）**：严格按 Tower 划分为 `WORKSPACE`（`Working Copy`、`History`、`Stashes`）、`BRANCHES`（自动按 `/` 折叠为目录层级，右侧直显 `↑2 ↓1`）、`REMOTES`、`TAGS`、`SUBMODULES`。
  - **分支点击语义**：**单击**左栏分支/标签仅在中栏浏览该引用的 `History`（不改变当前 `HEAD`）；**双击**或右键选择 `Checkout` 才执行检出切换。
  - **场景 A —— 选中 `Working Copy`**：中栏呈现 **仓库状态横幅 / 提交编写面板（Commit Composer）+ 变更文件列表**（支持目录树/扁平视图切换，文件左侧配全选/半选态暂存复选框）；右栏展示当前选中文件的可交互 Diff。
  - **场景 B —— 选中 `History` / 某个分支 / 标签**：中栏切换为带彩色分支拓扑线（Commit Graph）的提交历史流与多维过滤栏；右栏切换为 **Commit 详情检视器**（顶部为完整说明、作者、SHA、Parent 切换与分支徽标，下方为该次提交的变更文件清单及对应 Diff）。
  - **场景 C —— 选中 `Stashes`**：中栏展示 Stash 列表（记录创建时间、原分支与备注），右栏直接预览该 Stash 内包含的文件变更与具体 Diff，支持顶部一键 Apply / Pop / Drop。

---

### 2.2 研发优先级分级（P0 → P1 → P2）

功能按 **基础主力闭环 (P0) → 灵魂肌肉记忆 (P1) → 进阶深水区 (P2)** 三个阶段推进：

#### P0：日常主力闭环（能安全接管日常看码、AI 提交与同步）
- **Bookmarks 书签与基础仓库状态机**
  - 实现仓库书签列表、最近打开记忆、快速切换及单仓窗口聚焦管理；`Clone` 仓库支持实时解析并展示远端传输阶段与百分比进度，支持中途取消并安全清理未完成的半成品目录。
  - **仓库状态机与逃生出口**：实时识别 `Normal`、`Unborn HEAD`（空仓库首次提交）、`Detached HEAD`（常驻提示并支持原地新建分支），以及 `Merging` / `Rebasing` / `Cherry-Picking` / `Reverting` 进行中状态。处于进行中/冲突态时，在 `Working Copy` 顶部明确展示当前流程进度、冲突文件列表，并提供 **`Continue` / `Skip` / `Abort`** 原生操作出口与外部编辑器快捷唤起。
- **双基准 Diff 检视与细颗粒度暂存**
  - **Unified / Split 与双 Diff 模型**：右栏支持一键切换 **Unified（上下）** 与 **Split（左右对齐）** 视图。针对部分暂存（`-` 半选态）文件，明确支持切换查看 **`Unstaged`（`Index → Working Tree`，可执行 Stage / Discard）** 与 **`Staged`（`HEAD → Index`，可执行 Unstage）**，确保用户始终精准知晓即将提交的内容。支持 `Ignore Whitespace` 展示开关（开启期间禁用局部 Hunk/Line Patch 写入以防行偏移失败）。
  - **图片与元数据可视化 Diff**：常见图片格式（PNG / JPG / SVG / WebP / GIF / ICO）变更时在右栏直观预览新旧图片对比（并排或切换检视）并展示尺寸与体积变化；纯文件权限变更（如 `100644 ↔ 100755`）或无内容修改的纯重命名清晰呈现元数据变更卡片，而非笼统降级为不可读二进制摘要。
  - **文件级与块级（Hunk）操作**：左侧复选框或 `Space` 键一键 Stage / Unstage 文件；右侧 Diff 每个 Hunk 头部提供 `Stage` / `Unstage` / `Discard` 按钮。
  - **文件右键菜单**：`Discard Local Changes`（附明确确认框，未追踪文件移入系统废纸篓）、**`Ignore`（一键追加至 `.gitignore`，支持精确路径、扩展名或目录，若文件已被追踪则提示需先移除追踪）**、复制相对/绝对路径、在 Finder / Explorer 中显示、用外部编辑器打开。
- **Tower 式提交面板与 AI Commit Message 生成**
  - **提交表单细节**：拆分 **Subject（首行标题，带 50/72 字符提示但不强制截断）** 与 **Body（详细正文）**；内置 **`Amend`（修正上次提交）** 开关（勾选回填上次信息且支持无新暂存仅改说明，取消勾选恢复原草稿；若当前 `HEAD` 已推送至远端，仅展示客观风险提示而不拦截）。
  - **✨ AI 生成 Commit Message**：
    - 在提交面板提供「AI 生成」按钮与快捷键（`Cmd/Ctrl + Shift + G`），通过 **OpenAI 兼容 HTTP 接口** 流式填入 Subject 与 Body，支持随时中止、重新生成或手动编辑。
    - 设置页完全开放给用户自主配置：`Base URL`、`API Key`、`Model`、**自定义 System Prompt**、单次上下文字符预算上限，以及是否附带当前仓库近期 `git log` 标题作为风格参考的开关。
  - **Git Hooks 可视化反馈**：执行本地 Git Hooks 时显示运行状态；若钩子报错失败，**完整保留已填写的 Commit Message** 并重新刷新真实 Index 状态，弹出终端 `stderr` 错误日志面板（提供 `--no-verify` 跳过钩子勾选项并如实标注可跳过范围）。
- **基础同步、安全强推、分支、Remotes、Tags 与 Stash 操作**
  - 顶部工具栏提供 `Fetch`、`Pull`（可选 Merge 或 **`Pull --rebase`**）、`Push`（可选 **`Force Push with Lease`**，底层绑定用户确认时的远端预期 OID `--force-with-lease=<ref>:<expected_oid>`，防止被后台 Fetch 静默冲掉保护）、新建分支、快速 Stash 及活动状态指示器。
  - 支持分支 Checkout、新建、重命名、删除、无 Upstream 时引导 Publish、Merge、Rebase；支持 Stash 创建（可选 **`Include Untracked Files (-u)`**）、Diff 预览、Apply / Pop / Drop；支持历史提交右键 **Checkout、新建分支/Tag、Revert Commit、Reset HEAD（Soft / Mixed / Hard 附明确说明）、复制 SHA**。
  - **`REMOTES` 完整管理**：支持左栏右键或设置中添加远程仓库（Add Remote）、编辑 Fetch/Push URL、重命名（Rename）、删除（Delete）及一键清理失效远程追踪引用（`Prune`）。
  - **`TAGS` 完整管理**：支持新建轻量标签与附注标签（Annotated Tag，兼容 GPG/SSH 签名）、检出标签、删除本地标签、删除远程标签及推送单个或全部标签（`Push Tags`）。
- **零侵入复用本地 Git 环境与单仓库身份配置**
  - 直接读取并遵循系统现有的 `.gitconfig`、SSH Agent 密钥、GPG/SSH Commit 签名、Git LFS 以及本地 Git Hooks；支持在仓库设置中查看并单独配置当前仓库级（`.git/config` 标准字段）的 `user.name`、`user.email` 与签名开关，便于区分工作仓与个人开源仓身份（通过 `git config --local` 读写标准 Git 配置，严禁在用户的代码仓库工作区目录内生成任何客户端私有配置文件）。

#### P1：Tower 灵魂交互手感（肌肉记忆核心）
- **行级精准暂存（Line-level Staging & Discarding）**
  - 在右侧 Diff 视图直接点击或鼠标拖选单行/多行行号区，即时执行 `Stage Lines` / `Unstage Lines` / `Discard Lines`，底层动态构造内存 Patch 完成精准行级操作。
- **直觉式跨栏拖拽交互**
  - **分支拖至分支**：弹出确认菜单（清晰指明源分支与目标分支方向）选择 **Merge** 或 **Rebase**。
  - **本地分支拖至 Remotes**：快速 Publish 发布远程分支并建立 Upstream 追踪。
  - **远程分支拖至本地 `BRANCHES`**：自动 Checkout 并在本地创建同名追踪分支。
  - **Commit 节点拖至分支**：自动对该分支触发 **Cherry-pick**。
  - **变更与 Stashes 互拖**：将 `Working Copy` 拖入左侧 `Stashes` 快速创建贮藏；将某条 Stash 拖回 `Working Copy` 快速 Apply。
- **分级安全后悔药栈（`Cmd + Z` / `Ctrl + Z`）**
  - 按操作类型提供可预期的本地撤销能力：对 Commit / Amend / Merge / Reset / 切分支 / 删分支 / Drop Stash 等操作记录前置引用与暂存快照；对 `Discard` 保存受影响文件内容的反向恢复数据。执行撤销前校验工作区是否发生外部二次修改，若存在冲突则展示恢复预览供用户抉择，绝不静默覆盖新改动。
- **无感协同与历史检索（Auto-Stash / Background Fetch / Filter Bar）**
  - 后台定时静默 Fetch（可开关及配置间隔），在左栏分支树与 Bookmarks 实时刷新 `↑/↓` 计数。
  - 当工作区存在未提交改动且尝试切分支或 Pull 时，提供可选的 **Auto-Stash（自动贮藏并在操作后恢复）** 快捷勾选项。
  - 在 Commit History 顶部提供 **多维即时过滤栏**（按提交信息、SHA、作者、文件路径过滤），并支持右键查看 **单文件变更历史（File History）与 Blame**。

#### P2：进阶深水区功能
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

### 3.1 技术栈选型全景（已定版）

| 架构层级 | 锁定技术选型 | 选型理由与职责说明 |
| :--- | :--- | :--- |
| **桌面应用容器** | **Tauri v2** | 复用系统原生 WebView（macOS `WKWebView` / Windows `WebView2`），轻量精悍，原生支持多窗口聚焦控制、系统菜单与快捷键。 |
| **前端视图框架** | **Svelte 5 (Runes) + TypeScript** | 编译期细粒度响应式、无虚拟 DOM 开销，高频切换列表、半选复选框联动与指针拖拽手感紧贴原生软件。 |
| **虚拟列表与代码高亮** | **`@tanstack/svelte-virtual` + `Shiki`** | 默认等高虚拟行渲染，Split 视图左右共用同一份对齐行模型避免同步漂移；`Shiki` 置于 Web Worker 按需加载语言并保留跨行语法状态（Grammar State）。 |
| **后端读引擎** | **Rust + `git2-rs` (`libgit2`)** | 规避 Windows 下高频拉起 `git.exe` 的进程开销；进程内毫秒级完成状态扫描、分支差值、拓扑遍历与 Diff 解析（对 LFS/复杂 Filter 等特殊场景支持降级调用 `git` CLI 只读兜底）。 |
| **后端写引擎** | **Rust 异步调用系统 `git` CLI** | 执行 Commit、Apply Patch、Push、Pull、Merge、Rebase 时通过独立参数安全调用本机 `git`（严禁拼接 Shell 字符串），兼容系统 SSH Agent、GPG/SSH 签名、Windows GCM 与 Hooks。 |
| **文件监听引擎** | **Rust + `notify`** | 监听文件系统变动信号（macOS `FSEvents` / Windows `ReadDirectoryChangesW`），结合防抖合并触发增量 Git 状态重扫。 |
| **AI 客户端与凭据存储** | **Rust + `reqwest` + `keyring`** | 后端直连 OpenAI 兼容 SSE 流并通过 Tauri Channel 推送前端（无 CORS 限制）；API Key 按需存取于系统 Keychain / Credential Manager。 |

### 3.2 消除“网页感”、还原 Tower 原生手感的四项铁律

1. **自绘指针拖拽替代 HTML5 原生 Drag & Drop**
   - 禁用浏览器默认 HTML5 Drag API，基于原生 **`Pointer Events` + Svelte 5 Runes** 自研轻量拖拽层，统一绘制跟随指针的半透明幽灵标签与目标高亮框，确保双端跨栏拖拽体验一致。
2. **接管桌面级焦点链与系统行为裁剪**
   - 全局屏蔽浏览器默认右键菜单、橡皮筋回弹（Overscroll）及控件区文本误选（`user-select: none`，仅对代码 Diff 文本、Commit 详情与输入框开放复制）。
   - 建立左/中/右三栏键盘焦点流转：支持 `↑/↓` 快速连续翻阅 Commit 实时刷新右侧 Diff，暂存当前文件后尽量保持列表选中位置与滚动锚点不变。
3. **大体积 Diff 分块切片保护（防 IPC 与渲染阻塞）**
   - 同时按 **行数、总字节数与单行超长字符数** 设定阈值（如超 3,000 行或单行压缩产物/锁文件），Rust 后端默认仅返回统计摘要，前端默认折叠并支持按 Hunk 手动展开，严禁一次性向 IPC 塞入巨型负载。
4. **原生级上下文菜单与非阻塞进度反馈**
   - 本地暂存操作即时响应；耗时操作（Fetch / Push / Hook 执行）在顶部工具栏活动区展示非阻塞状态，支持查看实时输出或取消（取消时清理整棵子进程树并重扫仓库状态）。

### 3.3 混合引擎一致性与跨平台避坑规范

- **全局仓库注册表与写前一致性校验**
  - Rust 进程按规范化 Git 目录路径维护单例仓库句柄与串行写队列（耗时 AI 请求与前端高亮绝不占用仓库写锁）；外部进程持有 `index.lock` 时友好提示重试，绝不擅自删除锁文件。
  - **严格读写隔离**：显式关闭 `git2-rs` 任何会隐式更新 Index 的选项（如 `DiffOptions::update_index(false)`）；每次 CLI 写操作完成后强制重新读取真实 Index 与 `HEAD`，并通过递增状态版本号广播至前端，丢弃过期的异步读结果。
  - **安全的 Patch 写入**：块级与行级操作统一由 `patcher.rs` 保留原文件字节特征（路径、末尾换行标记、`LF/CRLF`）拼装标准 Patch，写入前复核源文件未发生外部变动，统一通过 `git apply --cached` / `git apply --reverse` 执行；若文件已被外部 IDE 修改则拒绝强打并自动刷新最新 Diff，严禁静默退化为整文件覆盖。
- **稳健的文件监听策略**
  - `.git/` 下定向监听 `HEAD`、`index`、`packed-refs`、`refs/` 以及 `MERGE_HEAD`、`REBASE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`rebase-merge`、`rebase-apply`、`sequencer` 等进行中目录，**避开 `.git/objects/`**。
  - 工作区跳过 `node_modules`、`target` 等未追踪巨型目录以防事件风暴，但所有文件变动仅作为刷新触发信号，最终状态一律以 Git 重新扫描为准（确保已被追踪的忽略文件修改同样不漏检），并配合窗口 `onFocus` 校验与手动刷新入口兜底。
- **跨平台环境与前后台认证分离（macOS vs Windows）**
  - **macOS `PATH` 非阻塞补齐**：启动首帧先采用内置常见路径供 `git2-rs` 秒开界面，后台异步提取用户登录 Shell 的 `PATH` 等必要环境变量用于 CLI 调用，避免重型 `.zshrc` 拖慢冷启动。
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

初始化 `/Users/kurisu/develop/workspace/turret` 仓库时，按如下模块化结构隔离 Svelte 5 前端与 Rust 引擎职责：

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
    ├── Cargo.toml               # 依赖：tauri, git2, notify, tokio, reqwest, keyring, trash, serde
    └── src/
        ├── main.rs              # 应用入口、单仓单窗口聚焦管理与原生菜单初始化
        ├── env_fix.rs           # macOS 异步 Shell PATH 提取、Windows CREATE_NO_WINDOW 与进程树管理
        ├── repo_manager.rs      # 全局仓库句柄注册表、串行写锁队列与状态版本号广播
        ├── watcher.rs           # 基于 notify 的 .git 进行中状态与工作区防抖文件监听
        ├── undo_stack.rs        # Cmd/Ctrl+Z 分级撤销栈（引用快照 + Discard 恢复数据 + 冲突校验）
        ├── ai/
        │   ├── client.rs        # OpenAI 兼容 SSE 流式客户端、取消控制与 Markdown Fence 解析器
        │   ├── context.rs       # Index Diff 提取(含 Unborn/Amend)、体积预算截断与可选 Log 组装
        │   └── keychain.rs      # 基于系统 Keychain / Credential Manager 的按需读取与内存缓存
        └── git/
            ├── state.rs         # 仓库状态机识别 (Normal/Unborn/Detached/Merge/Rebase/CherryPick/Revert)
            ├── reader.rs        # 基于 git2-rs 的只读状态扫描、双基准 Diff、拓扑图与 Stash 解析
            ├── patcher.rs       # 写前校验与 Hunk/Line 级内存 Unified Patch 构造器
            └── cli_writer.rs    # 参数化调用系统 git 执行写操作、捕获 Hook 输出与安全强推保护
```

---

## 6. 分阶段迭代路线图

为保证开发节奏稳健可控，将 Milestone 1 内部按依赖顺序拆分为三个可独立自用验收的子阶段推进：

### Milestone 1：能安全接管日常开发的“Tower 核心闭环 + AI 提交器”
- **`M1.0` 本地看码与 AI 提交最小闭环**
  - [ ] 完成 Tauri v2 + Svelte 5 + TypeScript 工程初始化，打通 macOS 异步 `PATH` 提取、Windows 静默调用 `git`、全局 `repo_manager` 串行写队列，以及 **窗口尺寸/三栏分割线宽度持久化与双端原生系统菜单栏绑定**。
  - [ ] 打通本地仓库打开、精细化 `notify` 自动监听刷新与 **基础仓库状态机**（识别 `Unborn / Detached / Merge / Rebase` 等状态并在 Working Copy 顶部提供 `Continue / Skip / Abort` 出口）。
  - [ ] 实现 Tower 经典三栏框架、`Working Copy` 文件级暂存、右侧 **Staged / Unstaged 双基准 Unified Diff**（Web Worker `Shiki` 高亮，含 **常见图片新旧可视对比与文件 Mode/纯重命名元数据卡片**）、普通 Commit + Git Hooks 报错面板，以及完整的 **AI Commit Message 流式生成模块**（含设置页、Keychain 按需读取、竞态取消与 Fence 解析）。
- **`M1.1` 多仓库管理与日常推拉同步**
  - [ ] 实现 **Bookmarks 仓库书签页**、单仓窗口自动聚焦、`Cmd+Shift+O` / `Ctrl+O` 快速切仓库、**带实时传输进度与中途取消清理的 `Clone`**，以及 **单仓库级 `.git/config` 标准 `user.name` / `user.email` 与签名配置**。
  - [ ] 上线基础 Commit History 列表与右栏详情检视、`Amend` 修正上次提交、`Fetch / Pull (--rebase) / Push` 及分支基础操作（单击看历史、双击 Checkout、新建、重命名、删除、Publish）。
- **`M1.2` 完整主力替代补齐**
  - [ ] 补齐 **Split 左右对齐虚拟滚动 Diff** 与 **Hunk 块级 Stage / Unstage / Discard**（含写前文件一致性校验）、右键写 `.gitignore` 与未追踪文件移入废纸篓。
  - [ ] 完成 `Stashes` 列表存取与预览、**`REMOTES`（Add / Edit URL / Rename / Delete / Prune）与 `TAGS`（轻量/附注创建、本地/远端删除、Push Tags）完整管理闭环**、历史右键 `Revert / Reset` 以及绑定预期 OID 的 `--force-with-lease=<ref>:<oid>` 强推保护。

### Milestone 2：注入 Tower 灵魂肌肉记忆
- [ ] 实现右侧 Diff **行级点选/拖选暂存与丢弃**（`patcher.rs` 行级 Patch 构造 + 半选态精准联动）。
- [ ] 绘制高性能彩色多分支提交拓扑图（Commit Graph），接入多维即时过滤栏与单文件历史（File History / Blame）。
- [ ] 上线基于 `Pointer Events` 的自绘跨栏拖拽（拖分支 Merge/Rebase、拖本地/远程分支发布与检出、拖 Commit Cherry-pick、拖变更进出 Stash）。
- [ ] 实装分级安全 **`Cmd/Ctrl + Z` 撤销栈**（带二次修改冲突检测预览）以及切分支/拉代码时的 **Auto-Stash** 闭环。

### Milestone 3：深水区打磨与双端打包分发
- [ ] 增加未推送提交的拖拽式 **交互变基（Interactive Rebase 排序、Squash/Fixup、Reword）**。
- [ ] 完成内置可视化 **冲突解决向导（Conflict Wizard：动态分支来源标注、区块级单侧采用与外部 Merge Tool 桥接）**。
- [ ] 完善 `Quick Actions` 全局指令框、`SUBMODULES` 进阶管理、深浅色自适应主题，并通过 GitHub Actions 配置 macOS Universal `.dmg` 与 Windows `.msi`/`.exe` 自动构建流水线。
