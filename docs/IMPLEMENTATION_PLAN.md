# Turret 实施计划：先把分支管理与合并做顺

[产品规格 §2.2](PROJECT_SPEC.md#22-第一阶段分支与合并优先)定义用户目标，[进度账本](PROGRESS.md)记录当前证据和唯一下一步。第一阶段从已有仓库开始，先用当前版本操作，再针对复现的问题改动。不要从 10P 重建项目，也不要把全部远期规划当作本次任务。

## 第一阶段验收顺序

在独立临时根中准备本地 bare 远端和两份克隆，固定身份与时间，隔离 Git 配置、应用数据和凭据。不要用项目仓、用户仓或共享引用的 worktree。**先确认桌面进程实际使用独立数据区，再启动客户端**。普通开发启动和 IPC 冒烟不等于隔离桌面验收。

| 顺序 | 在图形界面中做什么 | 用什么判断完成 | 现有对照 |
|---|---|---|---|
| 1 · 从分支到合并 | 在 main 单击浏览另一分支；从 main 新建并切到 feature/login，改两个文件，只暂存并提交其中一个。处理完余下改动后切回 main，明确将 feature/login 合入 main。 | 浏览不切换 HEAD；本次提交只包含选定改动，另一份改动仍在工作区。确认框显示来源和当前目标。快进后 main 指向功能分支提交；分叉后核对合并提交的两个父节点及各自 Diff；已是最新时不多建提交。已合并的本地分支可安全删除。 | b02、b03、b07，文件级暂存与普通提交按 §5.1 |
| 2 · 失败后能继续工作 | 重命名本地分支，尝试普通删除当前或未合并分支；带着会被覆盖的改动切换。让两条分支改同一行，用两份相同起态分别走解决后 Continue 和 Abort。再单独做一次 Rebase。 | 普通删除与覆盖本地改动的切换应被拒绝，引用、未提交内容和暂存范围不变。冲突未解决时不能继续，解决并暂存后能继续；中止后核对原分支、HEAD、Index 和工作区。Merge 不能 Skip，变基不改错分支。 | b07、U11、状态横幅与 operation.exit |
| 3 · 与远端协作 | 浏览远端引用，区分分离头和本地跟踪分支。无上游先 Publish，另一克隆推进远端。用独立对照分别验证 Fetch、两种 Pull、Push 与非快进拒绝。 | 对照上游、领先/落后和两端 OID。Fetch 不改工作区，拒推不强推；冲突按第 2 步处理。从远端建立跟踪分支后，HEAD 应指向本地分支，上游指向所选远端分支；分离头不算通过。 | b02、b05、b06、b07 |
| 4 · 换仓与复用 | 收藏并切换两仓，回看历史、父提交与差异，修正上次提交；单独验证 Clone 成功和取消。 | 当前分支、选中提交、草稿和进度不串仓；取消无误删、不假报成功。Git 身份沿用仓库配置，修改身份另验。 | b01、b03、b04、b08、b09 |

**本轮先做第 1、2 步。** 每步记录版本、起态、用户动作、界面反馈、Git 前后结果与阻塞点。优先修影响数据、合并方向、操作完成或冲突恢复的问题；不为了复刻菜单数量提前开发拖拽、AI 增强或平台隔离服务。用户无需敲命令完成 Git 操作，验证者用 Git 只读对照；编辑文件可使用外部编辑器。

### 如何判定进展

- **入口已接通**：组件、IPC 和 Git 操作可追踪，但不能据此宣布用户操作可用。单测、内存 UI、真实 Git、真实桌面分列，缺哪项写哪项。
- **桌面实测通过**：同一候选的操作和 Git 结果均符合预期。交互有疑问按 §1.1 在专用测试仓核对 Tower。未实测不得估算 Tower 覆盖率。
- **遇到问题**：记录最短复现与影响，先补失败对照，再由实现者小步修复，独立验收者重走原路径。若无法隔离，只做已有隔离测试与静态核对，不读取真实应用数据。安全问题按 §6 停止受影响的操作，保留未解决记录，不扩大到无关功能。

定向入口（仓库根目录，按需运行；不替代 §4–5 门禁）：

```sh
pnpm run test:unit 11C.2.test.ts 11C.3.test.ts
pnpm run test:ui b.test.ts -t 'b02:|b03 & b04:|b07:'
pnpm run test:ui a03.test.ts
(cd src-tauri && cargo test --locked --test acceptance -- b::b02_refs_tree b::b03_history b::b07_branch --test-threads=1)
```

## 工程里程碑与适用范围

下面保留既有编号、工程依赖、文件边界和门禁，便于核对历史证据。**产品优先级决定下一步验证什么，工程门禁决定能否晋级。** 当前在 M1.1 内验证已有能力，不启动 12P。基础分支关系展示属于第一阶段体验目标；完整拓扑原排 M2，若需提前实施，先明确受影响的接口、测试和排期。其余提效功能按用户实际痛点排序。

§1–6 的波次流程在明确启动对应实施任务时适用。已有账本按 §1.5 恢复，不自动执行后续里程碑。编写或审阅计划不启动实施。文档调整、只读核对或定向测试不产生绿灯检查点，也不授权推送或发布。

| 阶段 | 工程范围 | 晋级后可选后继 |
|---|---|---|
| M1.0 | 本地仓库、布局恢复、原生菜单、状态出口、文件暂存、文本与图片及元数据 Diff、提交、Hooks、AI | 11P |
| M1.1 | 多仓、Clone 进度与取消、仓库身份、History、Amend、同步与分支 | 12P |
| M1.2 | Split、Hunk、文件菜单、Stash、历史操作、安全强推、Remotes 和 Tags 全管理 | 20P |
| Milestone 2 | 行级操作、拓扑检索、拖拽、撤销、后台 Fetch 与 Auto-Stash | 30P |
| Milestone 3 | 交互变基、冲突向导、快捷动作、子模块、主题、双端打包流水线与本机安装验收 | 输出本机交付结论和跨端签收清单 |

## 1. 多子代理协作总则与防冲突机制

### 1.1 角色、调度与实机求证

| 角色 | 负责的决定和交付 | 边界 |
|---|---|---|
| C · Coordinator 主协调代理 | 记录起点、拆依赖、发放与回收写权限、冻结契约、串行接线、汇总验证和放行 | 唯一共享文件写者与合入人，不代替 V 自签 |
| X · 只读探索 / Tower 实机求证 | 读规格、复现 Git 状态、操作本机 Tower，回报行为表和脱敏证据 | 项目零写入，只操作专用测试仓库，不接触用户工作仓库 |
| R · Rust 引擎 | 负责分配到的环境、注册表、监听、读引擎、CLI、Patch 或撤销模块 | 只能经冻结接口跨模块调用，不能绕过队列 |
| F · Svelte 工作区 | Svelte 5 Runes 组件、特定 store、Worker、焦点和交互测试 | 只经 `ipc.ts` 访问后端，不直接执行 Git、保管密钥或推断仓库真值 |
| A · AI 与凭据 | Rust 上下文、SSE 解析、请求生命周期、系统凭据 | 不接管提交表单或写锁。设置与草稿界面由 F 实现 |
| T · 夹具与测试 | 隔离 Git 仓库、模拟流、自动化用例、性能采集 | 只写指定测试文件，不改生产实现来迁就测试 |
| V · 独立验证 / 审校 | 在合入候选上复跑、核对 Tower、检查数据安全与性能，给出放行意见 | 项目零写入，不能由本项实现者兼任。问题交原 owner 修复 |

- 每个并行波次同时派发 2–4 个彼此独立的任务。同一字母可有多个实例，以任务 ID 区分。只读任务用探索能力，写任务用受限读写能力。强依赖、共享文件变更、收口由 C 串行处理。
- 使用宿主提供的等价能力，例如 Codex `spawn_agent`、Antigravity `invoke_subagent` 或其他任务接口。大量任务优先使用原生工作流，否则分批聚合。默认不开启团队或蜂群模式。宿主缺并发能力时保留同一任务卡、隔离和验收顺序，按依赖串行执行，独立审校仍需独立执行者。
- C 派发后不轮询等待。可准备只读审校、对照用例与证据清单。以完成或阻塞通知收口，未回报的写权限不得转授。桌面键鼠同一时刻只交给一位操作者。
- **凡 AI Commit 以外的交互有疑问**，暂停该交互决策，指定 X 调用当前宿主的 Computer Use 操作本机已安装的 Tower。记录系统、Tower 版本、仓库起态、菜单层级、按键、焦点、前后画面和 Git 结果。当前宿主实操是硬门，缺本机证据须补齐。异构平台独立登记 `DEFERRED_CROSS_HOST`，按第 5 节做本地契约校验，禁止凭网页、记忆或另一平台推定。Tower 与明文规格冲突时交 C 列明差异，涉及产品取舍请用户裁定。

### 1.2 契约先行（Contract-First）

C 在每次扇出前发布一份冻结清单，含基线版本、未提交差异快照标识、以下共享文件的内容摘要、命令与事件样例、错误样例、可用桩、写集和验收编号。无变化也须确认摘要。所有子代理可读，整个扇出期间连 C 也不改冻结区。

| 冻结区，均由 C 独写 | 派发前必须确定 |
|---|---|
| `package.json`、`pnpm-lock.yaml`、Node 版本文件、Vite / TS / Svelte 配置 | pnpm 与 fnm 环境、脚本、测试入口、`@tanstack/svelte-virtual` 等高虚拟行、Shiki Worker 构建、依赖版本和许可证。由包管理器生成锁文件 |
| `src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、Tauri 配置、权限、构建入口 | 以锁文件和现有特性为准，核对 Tauri、Tokio、Serde 等实际依赖、平台条件和最小权限。规划中的库不是新增依赖授权 |
| `src/lib/ipc.ts`、`ipc_m11.ts`、`src-tauri/src/ipc.rs`、`ipc_m11.rs`、入口与模块导出 | Rust DTO 和 TS 映射、命令注册表、Channel / 事件名、参数、成功与错误返回、取消与订阅释放、序列化金样 |
| `src/app.css` 全局样式 Token、应用壳、共享 store 接口、菜单与快捷键表 | 字号、行高、栏宽、间距、焦点、增删色、明暗语义、可复制区域、动作优先级。组件只消费 Token |
| 测试入口、夹具公共 API、性能基线表 | 各阶段用例 ID、测试过滤器、固定种子、平台与判定口径。未完成的能力通过隔离桩支持并行开发，不伪造生产成功 |

**最低跨层契约**（名称供 C 在脚手架中统一落定）。

| 契约 | 两端共同遵守的语义 |
|---|---|
| 仓库与读结果 | 规范化实际 Git 目录映射 `repo_id`，区分 linked worktree 与共享 refs。快照带单调递增的 `state_version`、`index_version`、HEAD 类型与可空 OID、操作种类、进度、冲突项和允许动作。空仓、分离头和进行中信息可组合。每次发布新状态推进状态版本，Index 内容变化推进暂存版本。前端按仓库、版本和当前选择丢弃迟到结果 |
| 状态与 Diff | 每路径独立表示 Index 和工作区状态。请求带基准、路径标识、选项和版本。响应区分摘要、分块、二进制，包含原始行号、Hunk 标识及源快照指纹。路径用可往返标识与显示文本分离，行号和显示文本不能直接充当 Patch |
| 写入与活动 | 结构化动作附仓库、目标、预期状态、`operation_id`，返回进度、输出、唯一终态与重扫版本。区分锁占用、过期、冲突、取消、认证、Hook / CLI 失败，保留可诊断 stderr 并脱敏。写后重读真实 HEAD 和 Index，失败与取消同样重扫 |
| AI | 每次生成冻结 `request_id + repo_id + index_version`、模式、基准 OID 和草稿修订号。Tauri Channel 帧带请求身份、序号、增量或唯一终态。取消幂等，旧帧无权覆盖编辑。凭据仅允许设置、清除和查询配置状态，禁止明文回读 |
| M1.0 窗口与分割线 | `LayoutSnapshot` 按规范仓库标识和窗口类型保存版本、显示器、逻辑坐标 x/y、宽高、左/中/右三栏宽度比例与 Working Copy 提交面板/文件列表上下高度比例。拖动结束、切仓、退出时将最终值原子落到应用数据区。重启和回切先恢复尺寸再还原比例，显示器消失、DPI 变化或越界时钳到可见工作区并守最小尺寸。旧窗迟到写入不得覆盖新窗 |
| M1.0 双端原生菜单 | C 冻结 `action_id → macOS Menu Bar / Windows 原生菜单路径、顺序、快捷键、作用域、可用条件、选中态、唯一 handler` 全表。覆盖应用/文件、编辑、视图/导航、仓库、分支/标签、远程同步、窗口、帮助及设置等动作，分组与系统保留项按本机 Tower 核实。原生菜单、右键、按钮与快捷键共用能力判断，携带活动窗口、仓库和焦点。M1.0 完成两端全表绑定与已交付动作，后续阶段的处理器按本表启用，未交付项不得空执行或冒充成功 |
| M1.0 媒体与元数据 | `DiffKind` 独立区分文本、图片、纯 Mode、纯重命名、其他二进制。按同一基准返回 old/new 路径、对象或工作区指纹、Mode、可空图片句柄、格式、像素宽高和字节数。PNG/JPG/SVG/WebP/GIF/ICO 支持有界按需取两侧预览，SVG 禁脚本和外链，新增/删除显式缺侧。内容相同的 `100644 ↔ 100755` 或仅换路径优先给元数据卡，混合修改保留内容与元数据，失效句柄拒读，不生成虚假 Hunk |
| M1.1 Clone | 目标尚无 `repo_id` 时按规范目标路径互斥。`operation_id + seq + phase + percent? + received/total?` 从 `git clone --progress` 的 stderr 分帧，支持回车覆盖、跨块和未知总量，按阶段展示。完成、失败、取消互斥。新建独占临时目录，成功校验后无覆盖交付并登记。取消先停整树、等待退出再清理本次半成品，校验归属、路径与外来变动，无法确认则保留并报位置。禁止删除既有目录或跟随替换的链接 |
| M1.1 仓库身份 | `RepoIdentity` 区分本地缺省、显式值与继承来源。查看和设置 `.git/config` 的 `user.name`、`user.email`、`commit.gpgSign` 三态签名开关（继承、开启、关闭），仅对用户指定字段用 `git config --local` 逐项取、设或清除，清除后回到继承。写前核对仓库、配置版本和共享 gitdir，写后重读并逐项报告。全局配置、签名格式与密钥不动 |
| M1.2 REMOTES | `RemoteSpec` 带名称、Fetch URL、Push URL 列表及继承状态、配置指纹。Add / Edit Fetch & Push URL / Rename / Delete / Prune 分离。确认绑定仓库、原名、目标和影响范围，重验后用参数化 Git 执行，刷新 remote、tracking refs、upstream 与差值。Prune 仅清已失效的对应远程追踪分支。凭据从诊断与证据中脱敏 |
| M1.2 TAGS | `TagSpec` 带完整 `refs/tags/…`、轻量/附注类型、消息、可选 GPG/SSH 签名、标签对象 OID 与解引用目标。创建、Checkout、本地删除、指定远端删除、推送单个或全部（Push Tags）分别绑定目标和确认快照。区分同名分支，远端按 ref 反馈成功、拒绝、取消与部分成功，重读两端，禁止隐式强推 |
| 扩展 | M1.1 加窗口聚焦、引用、历史分页与父节点、Amend 和同步参数。M1.2 加选区、Stash 身份与确认时的预期 OID。M2 加行选择、撤销快照、拖放意图和定时任务。M3 加变基步骤、冲突来源、子模块与动作搜索 |

**动作表的双端固定键位**　Open Quickly 为 `Cmd+Shift+O` / `Ctrl+O`，Quick Actions 为 `Cmd+Shift+A` / `Alt+Shift+A`，Stage All 为 `Cmd+Shift+E` / `Ctrl+Shift+A`，AI 生成为 `Cmd+Shift+G` / `Ctrl+Shift+G`，撤销为 `Cmd+Z` / `Ctrl+Z`。编辑焦点先走系统文本撤销。每个动作在每端都有映射或有据可查的系统差异，测试按动作集合做双向差集和重复触发检查。后续每次新增动作均由 C 同步更新两端映射和金样。

需要新增依赖、字段、事件或 Token 时，向 C 交“现契约、最小变更、影响消费者、兼容方式、补测项”。暂停依赖该变更的任务，不私建影子 DTO。C 等相关写者交回权限，评估影响，重大架构、数据结构、协议变更或迁移先说明并取得确认，再单独改动、更新样例、重发冻结版本。旧版回报不得直接合入。

### 1.3 文件互斥与隔离

1. C 保存 `git status --short --untracked-files=all`、当前基线、已有修改及未跟踪文件清单，记录每张任务卡的实际文件集合。展开目录、别名、大小写、符号链接及生成文件后检查两两交集为空。重命名需同时持有源和目标，父目录通配不可覆盖已派子路径。
2. 在同一工作区只并行互斥写集且不会互相干扰编译的任务。需要独立编译、并行验证不兼容方案、存在生成物争用、相邻高耦合改动或原工作区有用户改动时，优先使用独立 git worktree 或宿主等价隔离空间。以相同冻结快照起步，未提交骨架通过受控补丁同步并校验摘要，不能仅依赖 HEAD。
3. 每任务独立构建目录、测试仓、端口、配置目录与临时凭据命名空间。worktree 仍可能共享 refs 和配置，真实 Git 操作测试另建临时仓。即使隔离也不并发改同一交付文件。确有重叠就拆为接口建议和后续串行实现，或回收后交 C 独写。
4. 回报用路径清单、含新增文件的差异包或隔离区引用。C 比对冻结版本和原始差异，先验路径再检查补丁可应用性，按“底层实现 → 消费者 → 接线与测试”逐份在候选区整合。冲突退回定向重做，禁止整树覆盖、自动选边、全仓格式化和擅自清理他人修改。通过集成门后才更新下一波基线，保留失败现场至复验完成。子卡回报与补丁合入不触发提交。完整开发任务按第 1.5 节由 C 执行本地检查点，禁止自动推送和发布。

### 1.4 子代理任务派发模板（Prompt Contract）

每张卡只派给一名执行者。C 将第 3 节的一行连同该节前置条件、下表字段和对应门禁展开，所有占位符须填实。

```text
任务 / 角色 / 宿主隔离区 / 基线与冻结摘要 / 上游已通过的波次 =
目标与非目标 = 规格章节、单一可验收结果、本轮不开放的功能
只读输入 = 接口签名、DTO/事件/错误样例、桩、Tower 证据、测试夹具和初始化步骤
独占写白名单 = 精确文件列表，含同模块单测和允许新增的文件。只读角色填空集
禁止 = 白名单外全部路径，尤其共享区、规格、锁文件、其他任务、用户仓库与真实远端
执行约束 = 不改契约、不自行转派、不提交/推送。交互存疑经宿主 Computer Use 求证本机 Tower
账本 = C 提供当前节点和事务基线，子代理只交回证据及候选路径，不写 docs/PROGRESS.md
自检 = 工作目录、逐条可执行命令、过滤器、预期用例数、失败分支、门禁 ID 和证据位置
阻塞 = 停止依赖项，回报最小复现、所需决策及影响。不以跳过、放宽断言或占位实现交差
跨端 = 当前宿主实测范围、双端契约断言、待异机构建或签收项。缺异机不报 BLOCKED
回报 = PASS / FAIL / BLOCKED，任务 ID，基线和摘要，改动路径与差异包，接口遵守情况
       每条命令的退出码和通过/总数，夹具前后状态，证据位置，风险、未测项、建议合入顺序
```

例如 `12B.1` 只领取 `src-tauri/src/git/patcher.rs` 及其内联单测，输入为 `12A` 的原始差异、来源指纹和已冻结的写请求。按第 4 节 R 类命令用 `git::patcher::` 过滤，逐项回报 `c02–c03` 对应构造与拒绝分支。缺 CLI 参数时只报契约需求。真实落盘由同波独立写者接入，C 合入后再跑端到端用例。

### 1.5 超长任务断点续跑与检查点协议（Long-Running Task Continuity Protocol）

#### 1.5.1 唯一账本与初始化

仅在真正启动 `10P` 时，C 先取 `git rev-parse HEAD`、分支、状态、存量差异和两个输入文档的 SHA-256，再创建 `docs/PROGRESS.md`。若文件已存在先恢复，不能覆盖初始化。账本在实施仓库内由 C 单写，与被测 Git 仓库严格隔离。若规格或计划带有用户未提交的改动，记录原始摘要和只读快照位置，恢复时带入核对，禁止将这些文件夹带进实施提交。以下是固定模板。尖括号是初始化时须替换的值，尚无事实填 `NONE`。每张表按下方集合**完整展开**，不把范围缩写留在账本。

```markdown
# Turret 长任务进度
运行 ID = <唯一 ID>    序号 = 1    更新时间 = <含时区>
工作区 / 分支 / 初始 HEAD = <位置和完整 SHA>    存量差异摘要 = <摘要及清单定位>
宿主 / 架构 / 屏幕档位 / 工具链 = <实测>
当前活跃阶段 = M1.0    当前波次 = 10P    子步骤 = 初始化
当前冻结契约版本 = <版本>    冻结清单 SHA-256 = <摘要>
最近一次绿灯检查点本地 Git Commit SHA = NONE
检查点事务 = <ID、门名、父 SHA、候选摘要、状态或 NONE>

## 冻结清单
| 相对路径 | 类型与版本 | 文件 SHA-256 | 样例或接口定位 |
|---|---|---|---|
| docs/PROJECT_SPEC.md | 输入 | <摘要> | <规格版本> |
| docs/IMPLEMENTATION_PLAN.md | 输入 | <摘要> | <计划版本> |

## 波次与任务卡
| 勾选 | 阶段 | 波次 | ID | 状态 | 负责人及写集 | 基线及隔离区 | 回报或失败复现 | 证据 |
|---|---|---|---|---|---|---|---|---|
| [ ] | M1.0 | 10P | 10P | IN_PROGRESS | C / 脚手架和账本 | <基线> | NONE | NONE |
| [ ] | M1.0 | 10A | 10A.1 | PENDING | R / E/env_fix.rs | NONE | NONE | NONE |

## 门禁与本机证据
| 波次或 G-M* | 门 / 用例 / 变体 | 候选摘要 | 宿主与刷新率 | A 轨结论 | B 轨本地契约 | 实测通过数/总数与证据 | V 意见 |
|---|---|---|---|---|---|---|---|
| 10P | Wave Integration Gate | NONE | <宿主> | PENDING | PENDING | NONE | NONE |

## DEFERRED_CROSS_HOST 待异构实机签收清单
| 来源门与用例 | 系统/架构/Hz 或 CI 目标 | 候选与产物摘要 | 未验原因 | 签收步骤及必交证据 | 责任人 | 状态 | 回执与日期 |
|---|---|---|---|---|---|---|---|
| <门与子项> | <异构目标> | <摘要> | <缺设备或外部权限> | <复验命令及实机步骤> | <人> | DEFERRED_CROSS_HOST | NONE |

## 本地检查点与恢复
| 事务 ID | 对应门 | 父 SHA | 候选摘要 | 校验结果 | 本地 Commit SHA | 下一步 |
|---|---|---|---|---|---|---|
| <ID> | <门> | <SHA> | <摘要> | <结果> | <完整 SHA 或 PENDING> | <目标> |

未交回写权限 / 待接线 ID / 失败现场 / 重试条件 = NONE
下一波次唯一启动指令 = RESUME 10P 初始化并冻结脚手架
```

- 从第 3 节唯一拓扑逐节点生成波次行，再按各表首列生成子卡行。`P`、`I` 各占一行，扇出同时保留父波和逐卡明细。核对五阶段、32 个波次（含 10 个串行节点）、84 张并行卡，另在门禁表列出所有 Exit、Wave 和五道晋级门，按第 5 节逐项附自动化、U、Q、性能与 B 轨证据。首建仅 `10P` 为 `IN_PROGRESS`，其余 `PENDING`。
- 卡和波次只用 `PENDING → IN_PROGRESS → DONE` 或 `IN_PROGRESS → FAILED → IN_PROGRESS`，仅 `DONE` 勾 `[x]`。派发前落负责人、基线、写集、隔离区与租约，回报、退回、换约、失败和复验立即更新。卡过 Exit 才勾选，父波过 Wave 并完成检查点才放行。门禁的 `HOST_VERIFIED`、`DEFERRED_CROSS_HOST` 不替代任务状态。待签收只进对应清单，不令父波永久进行中。
- 冻结区按第 1.2 节逐文件列全，含两份文档、依赖锁、配置、IPC、菜单、Token、样例与测试入口。路径统一仓库相对 POSIX 表示，按路径 UTF-8 字节排序，每行以“文件 SHA-256、两个空格、路径、LF”拼接，整体再算 SHA-256。文件按原始字节算，保留 CRLF 差异。候选摘要另涵盖全部交付文件及删除清单。两者均排除动态账本、构建缓存、宿主证据和 `.git`。冻结内容改变须升版本，保留前版及原因。
- `下一波次唯一启动指令` 始终只有一条，指向本次已授权范围内的下一项操作；历史检查点的下一步仅供核对。正式波次依赖顺序不变，`I` 后先验本阶段晋级门，不因通过定向检查跳门或自动开下一阶段。

#### 1.5.2 波次本地检查点提交（Local Checkpoint Commit）

每通过一次 Wave Integration Gate（含 P、各扇出和 I）或一次 `G-M*`，C 都执行一次以下事务。`I` 与 `G-M*` 分两次留锚，即使第二次只新增验收记录。正常全程共 37 个绿灯检查点。失败、未验、仅子卡完成均不产生绿灯提交。

1. **先原子记账**　收回写权限，V 核验证据，C 固定候选摘要、父 HEAD、唯一事务 ID 与下一步，在账本写入本门结果、勾选、冻结清单和待签收项。保留上一绿灯 SHA，事务状态写 `PREPARED`，新行的本地 Commit SHA 写 `PENDING`，唯一指令先指向完成本事务。每次更新均校验上次序号，使用同目录临时文件写全、刷盘、原子替换并重读，不能并发改账。
2. **再本地提交**　只暂存本批明确归属的文件与账本，逐项复核 `git diff --cached --name-status`、`git diff --cached --check` 和完整暂存差异。已有用户暂存或混合修改时用独立干净候选分支与工作区，保留原索引，禁止整仓添加。确认父 SHA、暂存内容与已验证候选一致后创建一条中文提交，例如 `chore(检查点): 通过 12B 波次集成门` 或 `chore(检查点): 通过 G-M1.2 晋级门`。正文记录事务 ID、契约版本、候选摘要和证据定位，不加署名。仅限 C 本地提交，未经用户明确指令禁止 `git push`、触发远端发布或上传制品。
3. **回填再派发**　核对新 HEAD 的父、事务 ID、文件与候选摘要，用 `git rev-parse HEAD` 的完整 SHA 原子回填最近绿灯和历史行，事务置 `SEALED`，切换唯一指令。提交无法内含自身 SHA，提交内保留 `PREPARED` 记录，回填随下一次检查点纳入版本。允许仅账本的预期脏差异，最后一次同样保留回填，禁止递归补交或 amend。若提交失败，保留待提交现场，修复后复核同一事务，禁止提前派发。若修复改变已验内容，作废旧事务并重过受影响的门。

#### 1.5.3 `/compact` 与跨会话冷恢复三步校准

1. **读账本**　读取磁盘 `docs/PROGRESS.md`、当前波次及相邻卡、失败复现、租约、证据、事务与唯一指令。先确认隔离区和遗留执行者，未回收的写权限不得重复派发。若工作副本丢失账本，先从已知本地检查点只读恢复记录，禁止直接重开 `10P`。
2. **对 Git**　核对工作区与分支、`git status --short --untracked-files=all`、暂存差异、`git rev-parse HEAD`、最近绿灯和事务。`PREPARED` 且 HEAD 仍为父时，标明待补完原事务，核对候选和暂存集。若 HEAD 已是带同一事务 ID 的直接子提交，标明只待回填，禁止重复提交。`SEALED` 时 HEAD 须匹配已记 SHA，初次未提交时比对初始 HEAD。未结束的波次逐文件核对已有改动和回报。
3. **验冻结摘要**　按原算法逐文件重算并比较清单，核对候选、测试入口、门禁证据和下一步依赖。三步一致后，先处理上一步确认的待提交或待回填事务，再照唯一指令恢复首个未完成节点，只派本次范围内未完成或需重验的卡。遇未知 HEAD、外来修改、写者未明、契约漂移或证据遗失，保留现场，按第 6 节定位、重冻或复验。不得靠对话记忆跳门、回滚用户文件或把待异机签收当本机故障。

## 2. 全模块文件所有权矩阵（File Ownership Matrix）

表中 `E/` = `src-tauri/src/`，`G/` = `src-tauri/src/git/`，`A/` = `src-tauri/src/ai/`，`U/` = `src/components/`，`S/` = `src/stores/`。下表划定可分配边界，目录名或模式不授予整目录写权限。列出的角色仅在领到对应波次白名单时可写，其余角色只读。新文件名为拟议分工，C 在派发前展开为具体路径。未列出的新路径先归 C 判定。

| 文件或目录 | 写者 | 交界与约束 |
|---|---|---|
| `docs/PROJECT_SPEC.md`、`docs/IMPLEMENTATION_PLAN.md` | 实施波次全员只读 | 分别给出产品边界及施工顺序，变更须另开文档任务 |
| `docs/PROGRESS.md` | C 独写 | 仅运行期 10P 初始化，原子记账、检查点 SHA、门禁及跨宿主签收，其他角色只读 |
| `package.json`、`pnpm-lock.yaml`、`.node-version`、`vite.config.*`、`tsconfig*.json`、`svelte.config.*`、`index.html` | C | 工程与检查入口，禁止子任务各自初始化 |
| `src/main.ts`、`src/App.svelte`、`src/app.css` | C | 窗口和三栏/上下分割槽、Token、主题与全局行为 |
| `src/lib/ipc.ts` ↔ `E/ipc.rs` | C | 唯一跨端 DTO、命令、错误和事件适配层 |
| `S/repo.svelte.ts`、`S/actions.svelte.ts` | C | 快照、选择、版本、双端菜单与快捷键动作分发、监听销毁 |
| `S/focus.svelte.ts`（10B.3）<br>`S/draft.svelte.ts`（10D.2 → 10E.2 → 11B.3）<br>`S/layout.svelte.ts`（10F.1）<br>`S/drag.svelte.ts`（20B.4）<br>`S/undo.svelte.ts`（20C.3） | F | 焦点、流式草稿、窗口与三栏/上下分隔比例、指针会话、撤销预览。消费 C 的版本和动作表 |
| `U/bookmarks/Bookmarks.svelte`、`U/bookmarks/OpenQuickly.svelte`（11B.1）<br>`U/bookmarks/CloneDialog.svelte`、`U/bookmarks/CloneProgress.svelte`（11D.1）<br>`U/bookmarks/FolderDrag.svelte`（30B.4） | F | 书签、快速打开、Clone 实时阶段/百分比与取消清理结果、文件夹拖组 |
| `U/toolbar/Toolbar.svelte`、`U/toolbar/Activity.svelte`（10E.3）<br>`U/toolbar/Sync.svelte`、`U/toolbar/Branch.svelte`（11C.3）<br>`U/toolbar/Push.svelte`（11C.3 → 12C.3）<br>`U/toolbar/Stash.svelte`（12B.4）<br>`U/toolbar/FetchStatus.svelte`、`U/toolbar/AutoStash.svelte`（20D.1） | F | 原生菜单同源动作、活动输出、同步、分支、显式 lease、Stash、定时状态与 Auto-Stash |
| `U/sidebar/Sidebar.svelte`（10B.3）<br>`U/sidebar/Branches.svelte`、`U/sidebar/RefTree.svelte`（11C.2）<br>`U/sidebar/Remotes.svelte`、`U/sidebar/RemoteDialog.svelte`（12D.3）<br>`U/sidebar/Tags.svelte`、`U/sidebar/TagDialog.svelte`（12E.2）<br>`U/sidebar/BranchDrop.svelte`、`U/sidebar/RemoteDrop.svelte`（20C.4）<br>`U/sidebar/Submodules.svelte`、`U/sidebar/SubmoduleDialog.svelte`（30B.4） | F | WORKSPACE、BRANCHES、REMOTES 添加、编辑 Fetch/Push URL、更名、删除、Prune，TAGS 轻量/附注标签、签名、检出、本地/远端删除、推送单个或全部 Push Tags、拖放与 SUBMODULES |
| `U/working-copy/StatusBanner.svelte`（10C.3）<br>`U/working-copy/FileList.svelte`（10C.3 → 20D.2）<br>`U/working-copy/Composer.svelte`（10D.2 → 11B.3）<br>`U/working-copy/AiControls.svelte`（10E.2）<br>`U/working-copy/WorkingCopySplit.svelte`（10F.1）<br>`U/working-copy/FileMenu.svelte`（12B.3 → 20D.2）<br>`U/working-copy/UndoPreview.svelte`（20C.3） | F | 状态、文件、提交与 AI、上下分割、文件菜单和撤销预览 |
| `U/commit-list/CommitList.svelte`（11B.2 → 20D.2）<br>`U/commit-list/CommitDetails.svelte`（11B.2）<br>`U/commit-list/HistoryMenu.svelte`、`U/commit-list/ResetDialog.svelte`（12C.2）<br>`U/commit-list/CommitGraph.svelte`、`U/commit-list/FilterBar.svelte`、`U/commit-list/FileHistory.svelte`、`U/commit-list/Blame.svelte`（20B.3）<br>`U/commit-list/RebaseEditor.svelte`、`U/commit-list/RebaseStep.svelte`（30B.2） | F | 分页、详情、Parent、历史动作、拓扑检索和变基计划 |
| `U/stash-view/StashList.svelte`、`U/stash-view/StashDetails.svelte`（12B.4）<br>`U/stash-view/StashDrop.svelte`（20C.4） | F | 身份与选中项、预览、拖动意图，复用右栏 Diff |
| `U/diff-viewer/DiffViewer.svelte`、`U/diff-viewer/UnifiedDiff.svelte`、`U/diff-viewer/shiki.worker.ts`（10E.1）<br>`U/diff-viewer/ImageDiff.svelte`、`U/diff-viewer/MetadataDiff.svelte`（10F.2）<br>`U/diff-viewer/SplitDiff.svelte`、`U/diff-viewer/alignedRows.ts`（12A.3）<br>`U/diff-viewer/HunkActions.svelte`（12B.3）<br>`U/diff-viewer/LineSelection.svelte`、`U/diff-viewer/LineActions.svelte`（20B.2） | F | 双基准与 Worker、PNG/JPG/SVG/WebP/GIF/ICO 图片新旧预览及尺寸体积、纯 Mode（100644 ↔ 100755）/纯重命名卡、Split 行模型、Hunk 和行级动作 |
| `U/conflict-wizard/ConflictWizard.svelte`、`U/conflict-wizard/ConflictBlock.svelte`、`U/conflict-wizard/MergeTool.svelte`（30B.3） | F | 动态来源、文件与区块选择、外部工具桥接 |
| `U/quick-actions/DragLayer.svelte`（20B.4）<br>`U/quick-actions/QuickActions.svelte`、`U/quick-actions/ActionResults.svelte`（30A.3） | F | 拖拽幽灵与动作搜索，消费动作目录和焦点协议 |
| `U/settings/GeneralSettings.svelte`、`U/settings/AiSettings.svelte`（10D.4）<br>`U/settings/RepoIdentity.svelte`（11D.2）<br>`U/settings/FetchSettings.svelte`（20D.1） | F | 路径、外部工具、AI、仓库 `.git/config` 的 `user.name`、`user.email` 与 `commit.gpgSign` 签名开关、定时 Fetch。Key 只显示配置状态 |
| `src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、`src-tauri/build.rs`、`src-tauri/tauri.conf.json`、`src-tauri/capabilities/`、图标与打包配置 | C | 依赖、权限、标识和平台目标 |
| `E/main.rs`、`E/lib.rs`、`E/git/mod.rs`、`E/ai/mod.rs` | C | 窗口注册与聚焦、尺寸位置和分割布局持久化、双端原生菜单完整动作映射、模块声明、命令装配 |
| `E/env_fix.rs` | R | 异步环境、前后台进程策略、Windows 静默与进程树取消 |
| `E/repo_manager.rs` | R | 规范路径、句柄、串行写、版本广播、共享引用协调 |
| `E/watcher.rs` | R | 定向探测与防抖、焦点和手动校验入口，只触发重扫 |
| `E/undo_stack.rs` | R | 引用、Index 和文件恢复数据，预览与二次修改校验 |
| `G/state.rs` | R | HEAD、流程、冲突和动作能力，供读引擎与写前检查复用 |
| `G/reader.rs` | R | 文件系统与只读系统 Git 扫描、文本/图片/Mode/改名 Diff、Remote 与 Tag、历史、拓扑、Stash |
| `G/patcher.rs` | R | 原始字节与选区构造、来源比对，向写引擎交付内存 Patch |
| `G/cli_writer.rs` | R | 参数化 Git、Hooks、Clone 进度与取消清理、git config --local 身份读写、Remotes/Tags 管理、lease 与撤销校验 |
| `A/context.rs` | A | 固定 Index 快照、提交模式、预算、可选近期标题 |
| `A/client.rs` | A | HTTP / HTTPS 传输、SSE、取消、超时和 Fence 解析，产生带身份的帧 |
| `A/keychain.rs` | A | 固定 Service、系统凭据按需访问与短期内存缓存 |
| `src-tauri/tests/acceptance.rs`、公共测试入口、协议金样、`E/platform.rs`、`tests/contract/platform.test.ts`、`src-tauri/tests/contract/platform.rs`、`.github/workflows/desktop.yml` | C | 注册、双端契约与条件编译检查、GitHub Actions 打包矩阵 |
| `src-tauri/tests/support/fixtures.rs`、`src-tauri/tests/support/sse.rs`、`tests/perf/support/seed.ts` | T · 10A.3 | 隔离 Git、传输、模拟流与性能样本。C 冻结其调用接口 |
| `src-tauri/tests/cases/<组>.rs`、`tests/ui/<组>.test.ts`、`tests/perf/<组>.ts`、`tests/ui/install.test.ts` | T | 组为 a、b、c、d、e 单个字母，按卡逐文件发放。b、c 组追加用例须等前波回收，安装测试仅 30C.1 |
| `tests/unit/<任务 ID>.test.ts` | F | 每个 F 卡单独的前端测试，和生产文件一起回收，禁止修改其他卡的用例 |

括号中的任务 ID 标明文件移交顺序。Rust 单测内联，前端单测、夹具与性能脚本在卡中逐个列名。共享组件接线通过 C 预置的槽位、动作和注册表完成，若必须编辑未获分配的父组件，先交 C 安排串行变更。`G/reader.rs`、`G/cli_writer.rs` 等多次复用文件按波移交，交接必须核对上一绿灯摘要。X、V 永远是空写集。

## 3. 分阶段与分波次实施编排（Wave-by-Wave Execution Plan）

下图是完整工程依赖图，箭头表示前置条件，不代表立即派发。`P` 是 C 的串行前置，`I` 是 C 的集成收口。正式波次结束须收回写权限、串行接线、通过 Wave Integration Gate 并完成本地检查点，阶段晋级另验。每个节点只消费前序产物或本波冻结的桩，不等待同波他人代码。第二列为该卡写集，第三列的编号对应 §5 验收项；X、V 不写仓库。

```mermaid
flowchart TD
  P10[10P] --> A10["10A ×4"] --> B10["10B ×4"] --> C10["10C ×4"] --> D10["10D ×4"] --> E10["10E ×4"] --> F10["10F ×3"] --> I10["10I → G-M1.0"]
  I10 --> P11[11P] --> A11["11A ×4"] --> B11["11B ×4"] --> C11["11C ×4"] --> D11["11D ×4"] --> I11["11I → G-M1.1"]
  I11 --> P12[12P] --> A12["12A ×4"] --> B12["12B ×4"] --> C12["12C ×4"] --> D12["12D ×3"] --> E12["12E ×3"] --> I12["12I → G-M1.2"]
  I12 --> P20[20P] --> A20["20A ×4"] --> B20["20B ×4"] --> C20["20C ×4"] --> D20["20D ×3"] --> I20["20I → G-M2"]
  I20 --> P30[30P] --> A30["30A ×4"] --> B30["30B ×4"] --> C30["30C ×4"] --> I30["30I → G-M3"]
```

### 3.1 M1.0 · 本地看码与 AI 提交

**10P · C 串行**　按第 1.5 节建账，确认本机系统 Git、桌面工具链、Tower 与刷新率。建立 Tauri v2 + Svelte 5 Runes + Vite + TypeScript 骨架、应用壳、Rust 可测库与第 4 节各入口。在 `E/platform.rs` 冻结跨端进程参数接口、策略与 platform_args 测试，10A.1 接入真实进程。就位最小双端编译夹具、窗口生命周期、动作表、应用数据目录和布局槽位，冻结模拟 Channel、进程适配、状态与 Diff 金样。指定行数、总字节、单行字符阈值和分块上限，备阈值前、等于、超出三组样本。空模块显式返回未接入，未实现入口不开放。实跑编译、类型、构建、真实双向 IPC 冒烟及 B 轨本地检查。

| 任务 ID | 角色与精确独占文件范围 | 给定输入 → 交付与本层断言 |
|---|---|---|
| 10A.1 | R · `E/env_fix.rs` | 进程参数和慢 Shell → 首帧用常见路径，后台提取登录 Shell PATH。分离输出、前后台认证、Windows `CREATE_NO_WINDOW` 与整树取消，断言孙进程退出和双端参数（a01） |
| 10A.2 | R · `G/state.rs` | 七类 HEAD/流程样仓 → 探测 Normal、Unborn、Detached、Merge、Rebase、Cherry-pick、Revert、进度与冲突。表测允许出口、无效动作及原地建分支（a02、a03） |
| 10A.3 | T · `src-tauri/tests/support/fixtures.rs`、`src-tauri/tests/support/sse.rs`、`tests/perf/support/seed.ts` | 固定种子 → 建空仓、部分暂存、流程、Hook、锁、图像、元数据、模拟 SSE 与大仓，断言真值可复建、测试目录独立（a01–a16、P10） |
| 10A.4 | X · 只读（∅） | C 预置独立样仓 → 用 Computer Use 记录 U10 三栏、上下分割、重开、系统菜单路径和键位、图片与 Mode/改名卡、状态出口、焦点和文件操作。逐项给起态及观察结果 |
| 10B.1 | R · `E/repo_manager.rs` | 环境与状态接口 → 规范 gitdir 注册、串行写、重读、版本广播及迟到拒收。并发、失败、取消与外部锁均可恢复（a04） |
| 10B.2 | R · `G/reader.rs` | 状态样本 → 只读扫描 HEAD / Index / 工作区、路径与两列状态，输出半选、未跟踪、冲突、固定 Index 快照与原始差异。验证 LFS / Filter 兜底、读不改 Index（a05、a06） |
| 10B.3 | F · `U/sidebar/Sidebar.svelte`、`S/focus.svelte.ts`、`tests/unit/10B.3.test.ts` | U10 和动作表 → 分区、层级、选中、三栏焦点流转、文本撤销、Space 与 Stage All。核对复制范围和菜单可用性（a06、a14） |
| 10B.4 | A · `A/keychain.rs` | 系统凭据适配器 → 固定 Service，设置、清除、已配置状态、首次生成读取及缓存失效。测拒绝授权和启动/打开设置零密钥读取（a10） |
| 10C.1 | R · `G/cli_writer.rs` | 同仓队列与状态能力 → 文件 Stage / Unstage、普通提交、Hooks 输出和可选跳过、分离头建分支、合法 Continue / Skip / Abort。测外部锁和失败重扫（a02、a03、a04、a06、a09） |
| 10C.2 | R · `E/watcher.rs` | 实际 gitdir 与共享引用目录 → 定向监听、防抖、焦点及手动校验。验证风暴与已追踪忽略项（a05） |
| 10C.3 | F · `U/working-copy/StatusBanner.svelte`、`U/working-copy/FileList.svelte`、`tests/unit/10C.3.test.ts` | 版本快照与动作桩 → 横幅、进度、冲突、编辑器、树形/扁平、全半选、Space 和滚动锚点。失败不显示假成功（a02、a03、a06） |
| 10C.4 | A · `A/context.rs` | 10B.2 固定快照 → 提取普通、空树、Amend 范围，独立于 UI 分块，组装变更类型、可选近期标题和均衡预算。Amend 先测数据，无工作区哨兵泄入（a10） |
| 10D.1 | R · `G/reader.rs` | 原始差异 → 双基准 Unified、行与来源标识、忽略空白、二进制摘要及三维阈值分块，验证展开完整性与旧版本拒绝（a07、a08） |
| 10D.2 | F · `U/working-copy/Composer.svelte`、`S/draft.svelte.ts`、`tests/unit/10D.2.test.ts` | 提交流程 → Subject / Body、50/72 提示、普通提交、Hook 活动与错误面板。草稿和流式预览分离，测试拒绝后不丢字（a09、a12） |
| 10D.3 | A · `A/client.rs` | 上下文与凭据接口 → 接收 OpenAI 兼容 SSE，URL 归一、超时、跨字节拼接、外层 Fence、停止和唯一终态。旧帧不得回写（a11、a12） |
| 10D.4 | F · `U/settings/GeneralSettings.svelte`、`U/settings/AiSettings.svelte`、`tests/unit/10D.4.test.ts` | 设置接口 → Git 路径、外部工具、Base URL、Key 设置/清除、Model、System Prompt、预算与近期标题开关。重开不回显密钥（a10） |
| 10E.1 | F · `U/diff-viewer/DiffViewer.svelte`、`U/diff-viewer/UnifiedDiff.svelte`、`U/diff-viewer/shiki.worker.ts`、`tests/unit/10E.1.test.ts` | 冻结 Diff 变体与 10D 文本 → 基准/空白切换、虚拟行、摘要展开、Shiki Worker 按需语言与跨行状态。快速切换不串色，为媒体与 Split 留渲染槽（a07、a08） |
| 10E.2 | F · `U/working-copy/AiControls.svelte`、`S/draft.svelte.ts`、`tests/unit/10E.2.test.ts` | 请求身份与表单 → 生成按钮和 `Cmd/Ctrl+Shift+G`，停止、再生成、手改、换仓及 Index 变更立即取消底层请求。旧帧无效（a11、a12） |
| 10E.3 | F · `U/toolbar/Toolbar.svelte`、`U/toolbar/Activity.svelte`、`tests/unit/10E.3.test.ts` | 活动事件和动作表 → 本地打开、刷新、活动输出与取消。操作中可选文件，终态解绑，工具栏和原生菜单只触发一次（a01、a09、a14） |
| 10E.4 | R · `G/reader.rs` | 10D 两侧来源 → 识别六种图片、有界预览与尺寸/字节，判纯 Mode、纯改名和混合情形。测同路径三版本、缺侧、损坏和越界读取（a15、a16） |
| 10F.1 | F · `S/layout.svelte.ts`、`U/working-copy/WorkingCopySplit.svelte`、`tests/unit/10F.1.test.ts` | C 的窗口事件、布局存储和三栏槽 → 实现左右分隔与上下分隔拖动、回切和重启恢复。测缩放、拔屏、末次写入和过期回调（a13） |
| 10F.2 | F · `U/diff-viewer/ImageDiff.svelte`、`U/diff-viewer/MetadataDiff.svelte`、`tests/unit/10F.2.test.ts` | 10E.4 句柄 → PNG/JPG/SVG/WebP/GIF/ICO 新旧对比、尺寸和体积变化，`100644 ↔ 100755`、纯重命名卡。测切换释放、缺侧、混合改动和无伪 Patch（a15、a16） |
| 10F.3 | T · `src-tauri/tests/cases/a.rs`、`tests/ui/a.test.ts`、`tests/perf/a.ts` | 已冻结样本 → 注册 a01、a02、a03、a04、a05、a06、a07、a08、a09、a10、a11、a12、a13、a14、a15、a16 与 P10。注入菜单错绑、布局串仓和错误图片基准证明断言有效，保留 Q0、Q10 的文件与数据流证据 |

**中间收口**　10A 后 C 结合 U10 和规格固定两端完整动作映射，在 `E/main.rs` 初始化 macOS Menu Bar 与 Windows 原生菜单、窗口坐标和布局读写，连到统一分发器，核对两端 action_id 全集。10B 后接通打开到快照，验证外写使旧快照失效。10C 后实测文件往返与首提，检查监听 `HEAD`、`index`、`packed-refs`、`refs/`、`MERGE_HEAD`、`REBASE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`rebase-merge/`、`rebase-apply/`、`sequencer/`，排除 `objects/`。10D 后跑 Rust→TS 流事件回放。10E 后实测菜单路由、预览句柄和文本高亮。10F 后 C 在应用壳接布局、分隔与媒体槽，清除本阶段桩，逐动作验证原生菜单与焦点联动。

**10I · C + V**　调整窗口和左中右三栏及上下分割线后重启，走原生菜单打开、图片和元数据切换、外部刷新、半选双基准、生成后手改、Hook 拒绝、保稿再提交、重读 HEAD，再制造冲突走出口。过 10I 集成门后独立跑 G-M1.0。

### 3.2 M1.1 · 分支、合并、多仓与日常同步

**11P · C 串行**　取得 G-M1.0 本机证据。冻结书签与最近列表、窗口聚焦、Clone 进度和终态、单仓身份、引用浏览与检出、历史游标、Parent、Amend、前台认证和同步参数。准备多仓窗口桩、本地 bare 远端、双克隆、可控慢传输和隔离的全局配置。交互有疑问先由 X 求证。

| 任务 ID | 角色与精确独占文件范围 | 给定输入 → 交付与本层断言 |
|---|---|---|
| 11A.1 | R · `E/repo_manager.rs` | 注册表与应用数据目录 → 多仓、别名去重、并发打开保留位、关闭释放订阅，持久化书签、分组与最近记忆。验证同仓只聚焦、不同仓互不覆盖（b01） |
| 11A.2 | R · `G/reader.rs` | 多仓样本 → refs 层级、差值、Fetch 时间和工作区摘要。按 ref 分页，返回详情、Parent、文件与 Diff，验证根提交与合并提交（b02、b03） |
| 11A.3 | R · `G/cli_writer.rs` | 目标互斥和进程事件 → Init、Clone 实时阶段/百分比解析、取消清树和半成品清理。测分片、无百分比、取消与交付竞争，失败不登记。接 Amend 含仅改说明，继承签名和 Hooks（b01、b04、b08） |
| 11A.4 | X · 只读（∅） | 独立样仓 → 核实 U11 快速打开、聚焦、分支浏览、历史详情、Amend、同步菜单、Clone 中止与仓库身份设置，记录回切后的窗口和焦点 |
| 11B.1 | F · `U/bookmarks/Bookmarks.svelte`、`U/bookmarks/OpenQuickly.svelte`、`tests/unit/11B.1.test.ts` | 多仓摘要与窗口命令 → 文件夹、最近、添加、Init、Clone 入口和 Open Quickly。重开同仓只激活原窗，书签差值刷新（b01、b02） |
| 11B.2 | F · `U/commit-list/CommitList.svelte`、`U/commit-list/CommitDetails.svelte`、`tests/unit/11B.2.test.ts` | 历史游标 → 虚拟列表、上下键连选、作者、SHA、完整说明、徽标、Parent、文件和 Diff。迟到详情不抢选择（b03） |
| 11B.3 | F · `U/working-copy/Composer.svelte`、`S/draft.svelte.ts`、`tests/unit/11B.3.test.ts` | 提交面板与 Amend 基准 → 回填和取消恢复、已推送提示、仅改说明提交。切换即停 AI，再生成使用新基准（b04） |
| 11B.4 | R · `G/cli_writer.rs` | 前台策略和队列 → Fetch、Pull Merge / Rebase、Push、Publish 和 Upstream。验证系统认证、拒推、取消与冲突接管（b05、b06） |
| 11C.1 | R · `G/cli_writer.rs` | 引用快照 → 分支新建、重命名、删除、Checkout、显式 Merge / Rebase。测试脏工作区、冲突重扫和 Abort（b07） |
| 11C.2 | F · `U/sidebar/Branches.svelte`、`U/sidebar/RefTree.svelte`、`tests/unit/11C.2.test.ts` | 引用与选择意图 → 路径折叠、差值、分支或标签单击浏览 History，双击或菜单 Checkout。验证两类意图和分支菜单（b02、b07） |
| 11C.3 | F · `U/toolbar/Sync.svelte`、`U/toolbar/Branch.svelte`、`U/toolbar/Push.svelte`、`tests/unit/11C.3.test.ts` | 同步命令 → Fetch、Pull 策略、Push、建分支和无上游 Publish，测认证等待、进度、取消和失败恢复（b05、b06） |
| 11C.4 | T · `src-tauri/tests/cases/b.rs`、`tests/ui/b.test.ts`、`tests/perf/b.ts` | 双克隆和认证替身 → 固化 b01、b02、b03、b04、b05、b06、b07 与 P11。验证多窗隔离、签名、分叉及历史连选。b01 的 Clone 界面子项在 11D 接通后执行 |
| 11D.1 | F · `U/bookmarks/CloneDialog.svelte`、`U/bookmarks/CloneProgress.svelte`、`tests/unit/11D.1.test.ts` | 11A.3 实时流 → 展示阶段、百分比或未知进度，取消等待清理终态，成功才打开。测重复取消、旧进度与清理失败提示（b08） |
| 11D.2 | F · `U/settings/RepoIdentity.svelte`、`tests/unit/11D.2.test.ts` | 身份 DTO 与配置桩 → 分仓显示 user.name、user.email、签名开关和继承状态，只提交已选变更。测切仓、取消、只改一项与部分失败回读（b09） |
| 11D.3 | R · `G/cli_writer.rs` | 冻结的仓库身份请求 → 经 `git config --local` 读写/清除 `user.name`、`user.email`、`commit.gpgSign`，队列内重验再回读。拒越界字段，验证共享配置和全局值未被误改（b09） |
| 11D.4 | T · `src-tauri/tests/cases/b.rs`、`tests/ui/b.test.ts` | 11C 夹具和慢传输 → 追加 b08、b09。测已有目录、跨块进度、清理竞态、两仓不同身份、继承和只读配置。校验 Q11 文件差集 |

**中间收口**　11A 后 C 在 `E/main.rs` 接注册、聚焦、关闭释放、失败回收和双端 Open Quickly。11B 后串通切仓、历史、Amend 与同步。11C 后统一菜单和工具栏，验证并发多窗不串流。11D 后接通 Clone 与单仓身份，确认应用数据、仓库配置和运行期账本三者隔离。

**11I · C + V**　从 Bookmarks 中断一次真实传输，再完整克隆。打开两仓分别设身份并提交，检查作者及签名，浏览非当前分支、Checkout、Amend、Publish，另一克隆推进后分别走两种 Pull。核对焦点、认证、冲突和 refs，过 11I 后验 G-M1.1。

### 3.3 M1.2 · 局部暂存与管理增强

**12P · C 串行**　取得 G-M1.1 本机证据。冻结原始 Patch、行来源、三种局部动作、空白禁写、废纸篓、Ignore、Stash OID、历史菜单、lease、RemoteSpec 与 TagSpec。`patcher` 只构造校验，`cli_writer` 持队列调用。备 CRLF、无末尾换行、多远端、同名分支与标签、双克隆推进样本。

| 任务 ID | 角色与精确独占文件范围 | 给定输入 → 交付与本层断言 |
|---|---|---|
| 12A.1 | R · `G/reader.rs` | 原始差异 → 无损 Hunk、路径、行尾和来源指纹，增加 Stash 列表、基准、文件与预览。测序号漂移（c01、c02、c03、c05） |
| 12A.2 | R · `G/cli_writer.rs` | 文件意图 → 确认后 Discard、未跟踪移入系统废纸篓，按路径/扩展名/目录追加 Ignore。测已跟踪提示、取消与废纸篓失败（c04） |
| 12A.3 | F · `U/diff-viewer/SplitDiff.svelte`、`U/diff-viewer/alignedRows.ts`、`tests/unit/12A.3.test.ts` | 行金样 → 共用对齐行、占位行和虚拟滚动，切回 Unified 保留位置。测长行、跨屏选择与空侧禁用（c01） |
| 12A.4 | X · 只读（∅） | 双克隆与文件样本 → 核对 U12 按钮方向、文件菜单、Stash、Reset 说明、强推确认、REMOTES 和 TAGS 全部入口及影响范围 |
| 12B.1 | R · `G/patcher.rs` | 两种基准与来源 → 构造内存 Unified Patch，保留路径、行尾与无换行标记。测失效、错选区和忽略空白时拒写（c02、c03） |
| 12B.2 | R · `G/cli_writer.rs` | 冻结 Patch 接口 → 队列内重验后经 stdin 给 Git。接 Stash、`-u`、Apply / Pop / Drop，重验身份。测 apply 失败与误删防护（c02、c03、c05） |
| 12B.3 | F · `U/working-copy/FileMenu.svelte`、`U/diff-viewer/HunkActions.svelte`、`tests/unit/12B.3.test.ts` | Hunk 能力与文件状态 → 基准动作、忽略空白禁写、失效刷新、确认、Ignore、复制相对/绝对路径、Finder / Explorer 和外部编辑器（c01、c02、c03、c04） |
| 12B.4 | F · `U/stash-view/StashList.svelte`、`U/stash-view/StashDetails.svelte`、`U/toolbar/Stash.svelte`、`tests/unit/12B.4.test.ts` | Stash 快照 → 时间、原分支、备注、文件预览、快速创建含未跟踪选项。验证 Apply / Pop / Drop 差异（c05） |
| 12C.1 | R · `G/cli_writer.rs` | 历史动作与确认快照 → Checkout、建分支、Revert、三种 Reset 与显式 lease。目标 ref 和预期 OID 不可替换，拒推不重试（c06、c07） |
| 12C.2 | F · `U/commit-list/HistoryMenu.svelte`、`U/commit-list/ResetDialog.svelte`、`tests/unit/12C.2.test.ts` | 历史选择 → 复制 SHA、检出、建分支、建 Tag 意图、Revert 和 Soft / Mixed / Hard 说明。测取消零写、冲突跳转，Tag 在 12E 接通（c06、c09） |
| 12C.3 | F · `U/toolbar/Push.svelte`、`tests/unit/12C.3.test.ts` | 11C 推送入口 → 确认远端、目标 ref、预期 OID。锁定快照，拒绝后展示新状态，重新确认前不重试（c07） |
| 12C.4 | T · `src-tauri/tests/cases/c.rs`、`tests/ui/c.test.ts`、`tests/perf/c.ts` | 写前屏障与双克隆 → 固化 c01、c02、c03、c04、c05、c06、c07 及 P12。比对字节、模拟后台 Fetch，c06 建 Tag 子项排到 12E |
| 12D.1 | R · `G/cli_writer.rs` | RemoteSpec 与双远端 → Add、分别 Edit Fetch/Push URL、Rename、Delete、Prune。重验配置和追踪范围，测重名、鉴权失败、旧快照与其他远端不变（c08） |
| 12D.2 | R · `G/reader.rs` | 配置与引用样本 → 读 Fetch/Push URL 继承与多值、tracking、标签类型、对象及目标、附注和签名状态。验证同名不混淆、刷新不残留旧名（c08、c09） |
| 12D.3 | F · `U/sidebar/Remotes.svelte`、`U/sidebar/RemoteDialog.svelte`、`tests/unit/12D.3.test.ts` | 冻结 DTO 与 U12 → 绑定 REMOTES 右键及设置入口，显示两种 URL、重命名影响、删除与 Prune 范围。测确认取消与失败回显（c08） |
| 12E.1 | R · `G/cli_writer.rs` | 12D 标签快照 → 轻量/附注创建、GPG/SSH 签名、检出、本地或指定远端删除、推单个及 Push Tags。测同名分支、拒绝、取消与部分成功后重读（c06、c09） |
| 12E.2 | F · `U/sidebar/Tags.svelte`、`U/sidebar/TagDialog.svelte`、`tests/unit/12E.2.test.ts` | 12D 读取与标签动作桩 → 侧栏/历史复用创建对话框，展示类型、说明、签名、目标，区分检出、两种删除和单个/全部推送。测错目标保护与逐项反馈（c06、c09） |
| 12E.3 | T · `src-tauri/tests/cases/c.rs`、`tests/ui/c.test.ts` | 两个独立 bare 远端、签名夹具 → 补齐 c06 真实建 Tag，追加 c08、c09。为 Q12 核对配置、tracking、远端 refs、签名与局部拒绝后实际结果 |

**中间收口**　12A 后 C 交付原始来源金样。12B 后先跑真实 Patch 往返、外部保存拒绝与 Stash 冲突。12C 后检查历史与强推，从确认追至 argv。12D 后接远端管理、刷新引用树与书签。12E 后接双入口标签和原生菜单，逐端点比对 Git 真值，清零待接线项。

**12I · C + V**　半选文件切 Split 并交替操作两基准，写前由 IDE 保存，再由另一克隆制造过期 lease。新增、改址、重命名远端，推送标签后分开删除，清理陈旧追踪引用再移除远端。核验文件、Index 和远端，过 12I 后验 G-M1.2。

### 3.4 Milestone 2 · 行级操作与跨栏交互

**20P · C 串行**　取得 G-M1.2 本机证据。冻结行选区与原始行映射、图泳道游标、过滤键、指针源/目标意图表、撤销前后快照与恢复预览、后台调度及 Auto-Stash 生命周期。先在统一写入口预留快照保护，测试双向拖动、异步计时与外部写入均可控。提供跨页合并图、待恢复条目和失败替身。

| 任务 ID | 角色与精确独占文件范围 | 给定输入 → 交付与本层断言 |
|---|---|---|
| 20A.1 | R · `G/patcher.rs` | 12B 原始行及 Hunk → 选单行、多行、离散行与跨 Hunk 重算上下文、范围和正反 Patch。测混合增删、CRLF、无尾换行、占位行与过期选区，未选字节不变（d01） |
| 20A.2 | R · `E/undo_stack.rs` | 操作前后样本 → 按仓库存引用、Index、Stash 身份及 Discard 反向内容，生成预览和重验条件。测失败不入栈、栈顶错仓、外部二改与取消后备份可用（d04） |
| 20A.3 | R · `G/reader.rs` | 分叉合并图和游标 → 输出彩色泳道及跨页父边，按消息/SHA/作者/路径过滤，读 File History 与 Blame。验证边、归属、改名路径和游标过期（d02） |
| 20A.4 | X · 只读（∅） | U20 样仓与键鼠脚本 → Computer Use 核实行号热区、选区、六类落点及方向、撤销冲突预览、过滤与 Auto-Stash。记录合法和取消路径的焦点与 Git 结果 |
| 20B.1 | R · `G/cli_writer.rs` | 20A 行 Patch、恢复条件和方向表 → 串行 Stage / Unstage / Discard Lines，接所有 d04 写前捕获、成功入栈与撤销重验，复用定向 Merge/Rebase、Publish、跟踪检出与 Cherry-pick。验证取消零写和目标分支无误（d01、d03、d04） |
| 20B.2 | F · `U/diff-viewer/LineSelection.svelte`、`U/diff-viewer/LineActions.svelte`、`tests/unit/20B.2.test.ts` | 双视图行映射 → 行号点击/拖选、跨屏滚动、Stage Lines / Unstage Lines / Discard Lines。测半选、空白禁用、占位行、切基准清选区与外写刷新（d01） |
| 20B.3 | F · `U/commit-list/CommitGraph.svelte`、`U/commit-list/FilterBar.svelte`、`U/commit-list/FileHistory.svelte`、`U/commit-list/Blame.svelte`、`tests/unit/20B.3.test.ts` | 20A 拓扑页 → 等高虚拟行画彩色父边，多维即时过滤和文件历史/归属检视。测跨页不断线、连输取消旧读、选中不漂移（d02、P20） |
| 20B.4 | F · `S/drag.svelte.ts`、`U/quick-actions/DragLayer.svelte`、`tests/unit/20B.4.test.ts` | 方向表与焦点协议 → Pointer Events 捕获、阈值、幽灵、落点高亮，释放只发一次意图。测 Esc、移出、失焦、pointercancel 与销毁清理，不执行 Git（d03） |
| 20C.1 | R · `E/repo_manager.rs` | 调度接口和前后台策略 → 分仓显式开关、可调间隔、去重、关闭释放。后台 Fetch 非交互，失败静默标记，成功广播差值。测慢请求、前台并发和 lease 不变（d05） |
| 20C.2 | R · `G/cli_writer.rs` | 既有 Checkout、Pull 与 Stash → 仅勾选时编排 Auto-Stash，按本次身份恢复。测 Pull 两策略、主操作中止、恢复冲突和其他条目插入，不能重复 Apply 或误 Drop（d06） |
| 20C.3 | F · `S/undo.svelte.ts`、`U/working-copy/UndoPreview.svelte`、`tests/unit/20C.3.test.ts` | 20B 撤销接口 → 文本焦点优先，展示操作范围、旧值与二改差异，确认传回校验条件。测取消、再次外写和切仓使预览失效（d04） |
| 20C.4 | F · `U/sidebar/BranchDrop.svelte`、`U/sidebar/RemoteDrop.svelte`、`U/stash-view/StashDrop.svelte`、`tests/unit/20C.4.test.ts` | 拖层和目标表 → 注册分支、远程引用、Stash 源与落点，显式标出源→目标及 Merge / Rebase 方向。测试无效落点和取消不发写动作（d03） |
| 20D.1 | F · `U/settings/FetchSettings.svelte`、`U/toolbar/FetchStatus.svelte`、`U/toolbar/AutoStash.svelte`、`tests/unit/20D.1.test.ts` | 调度与自动贮藏事件 → 绑定开关、间隔、静默告警、切分支/Pull 可选勾选与恢复失败入口。重开不重复计时，不吞前台认证（d05、d06） |
| 20D.2 | F · `U/working-copy/FileList.svelte`、`U/working-copy/FileMenu.svelte`、`U/commit-list/CommitList.svelte`、`tests/unit/20D.2.test.ts` | 20C 落点与文件查询 → 挂 Working Copy 源/目标、Commit 拖动源、File History / Blame 右键入口。测 Stash 双向、目标分支 Cherry-pick 与点击拖动互斥（d02、d03） |
| 20D.3 | T · `src-tauri/tests/cases/d.rs`、`tests/ui/d.test.ts`、`tests/perf/d.ts` | 行字节金样、可控计时和双克隆 → 固化 d01、d02、d03、d04、d05、d06，重跑 c07 的真实定时竞态，收集 P20 帧时间与 Q20 的错误落点、二次修改和恢复证据 |

**中间收口**　20A 后 C 签发行级、撤销与跨页样例。20B 后先验字节回归和撤销保护再接分发器，图与筛选挂进 History。20C 后验证调度、用户前台操作与 lease 互不覆盖，定位失败条目。20D 后 C 在壳层接各拖放槽、全局撤销、设置和菜单，逐对回放全部源与目标，包括取消。

**20I · C + V**　手工行选暂存和丢弃，制造外部二改验证撤销，逐对拖放并对比目标引用。让后台取回和前台推送竞争，复核 Auto-Stash 冲突，实测 10,000 条拓扑滚动。过 20I 后验 G-M2。

### 3.5 Milestone 3 · 进阶操作与双端分发

**30P · C 串行**　取得 G-M2 本机证据。冻结交互变基计划及预期 HEAD、冲突来源和区块、外部工具回读、子模块身份、动作目录、深浅色 Token 与构建矩阵。C 在 `.github/workflows/desktop.yml` 配置 GitHub Actions 的 macOS Universal `.dmg`、Windows `.msi` 和 `.exe`，统一版本、目标、校验值清单、本地等价构建与安装测试入口。备旧版安装基线、干净测试账户与独立样仓。仅配置和本地验证，不自动触发远端。

| 任务 ID | 角色与精确独占文件范围 | 给定输入 → 交付与本层断言 |
|---|---|---|
| 30A.1 | R · `G/state.rs` | Merge 与 Rebase 冲突样本 → 判定流程、当前步骤、暂停原因、真实分支与提交来源、可用出口。测同一对分支反向语义、重启续接、缺失来源不猜测（e01、e02） |
| 30A.2 | R · `G/reader.rs` | 上游与未合并索引 → 读取未推送边界、父链、三方内容及区块指纹、gitlink 与实际子模块版本。测缺侧文件、脏子模块与 HEAD 漂移（e01、e02、e03） |
| 30A.3 | F · `U/quick-actions/QuickActions.svelte`、`U/quick-actions/ActionResults.svelte`、`tests/unit/30A.3.test.ts` | 冻结动作目录与焦点协议 → 搜分支、Commit、同步及设置，键盘选择、取消和归还焦点。测切仓丢弃旧结果、禁用态与主题切换（e04） |
| 30A.4 | X · 只读（∅） | C 预制未推送历史与冲突 → Computer Use 核对 U30 拖动排序、叠放菜单、暂停/继续、来源说明、外部合并、子模块、书签拖组及 Quick Actions。交付可复验的方向和菜单表 |
| 30B.1 | R · `G/cli_writer.rs` | 30A 快照与计划 → 队列内重验 HEAD 和步骤，参数化执行交互变基、暂停与恢复。按来源采用文件或区块、调用外部工具再读未合并项，接子模块添加/初始化/更新。测过期、冲突、取消和脏状态保留（e01、e02、e03） |
| 30B.2 | F · `U/commit-list/RebaseEditor.svelte`、`U/commit-list/RebaseStep.svelte`、`tests/unit/30B.2.test.ts` | 未推送序列与拖层 → 重排、拖叠 Squash / Fixup、右键 Reword / Edit / Drop、确认计划、暂停和 Abort。测旧 HEAD 禁止提交旧计划及焦点恢复（e01） |
| 30B.3 | F · `U/conflict-wizard/ConflictWizard.svelte`、`U/conflict-wizard/ConflictBlock.svelte`、`U/conflict-wizard/MergeTool.svelte`、`tests/unit/30B.3.test.ts` | 三方区块与来源 → 隐藏原始标记，显示实际分支和提交，文件/区块选边或唤起 VS Code、Cursor、Sublime Merge。测流程反转、手改保留和工具失败后回读（e02） |
| 30B.4 | F · `U/sidebar/Submodules.svelte`、`U/sidebar/SubmoduleDialog.svelte`、`U/bookmarks/FolderDrag.svelte`、`tests/unit/30B.4.test.ts` | 子模块快照及指针会话 → 添加、初始化更新、版本差异与脏提示。书签跨文件夹拖放只改应用数据，取消不变，重启保序（e03） |
| 30C.1 | T · `src-tauri/tests/cases/e.rs`、`tests/ui/e.test.ts`、`tests/perf/e.ts`、`tests/ui/install.test.ts` | 30B 预构建包与可重建样仓 → 固化 e01、e02、e03、e04、e05，区分本机安装、矩阵契约及异机签收脚本。校验 P30 包体与安装后性能，错误架构和缺文件必须报错 |
| 30C.2 | V · 只读（∅） | 30B 候选和独立副本 → 重放变基中断、冲突选边与外部修改，逐次核对父图、树、暂存与可恢复性。按 e01、e02、Q30 给出差异和放行意见 |
| 30C.3 | X · 只读（∅） | 预构建安装版和本机 Tower → 配对回放 U30、深浅色、系统菜单与焦点，复查 U10、U11、U12、U20。给出按键、截图和 Git 真值，标出待异机核验项 |
| 30C.4 | V · 只读（∅） | 独立于 30C.2 的审校者取得矩阵、包清单和本地摘要 → 核对最小构建权限、版本、架构、文件、凭据和私有数据。分列 e05 已实测与待签收范围，审计 Q30 |

**中间收口**　30A 后 C 核对来源、动作可用性、双端快捷键，接系统主题与全局 Token。30B 后在临时仓核实历史重写、冲突中断恢复及子模块边界，接齐入口，生成本机预构建包与清单。30C 后 C 回收所有权限再修订主题和流水线，修复由原 owner 复验，重新构建受影响产物。桌面独占排时，其他审校仅在独立副本跑脚本。

**30I · C + V**　C 从同一最终候选重建本机安装包，V 干净安装并复验升级、启动、完整工作流与卸载。先过 30I 集成门，再跑 G-M3 的本机全量和 B 轨本地检查。C 按第 6 节逐目标输出最终跨端验收清单，封存本地检查点。缺异构实机、另一刷新率或 GitHub Actions 运行权限仍可完成本机交付，禁止把本地构建写成远端签收。

## 4. 多级质量门禁（Quality Gates）

### 4.1 检查入口与子代理提交门禁（Subagent Exit Gate）

下列是 `10P` 由 C 建立并实跑的命令约定。前端命令从仓库根执行，Rust 命令从 `src-tauri/` 执行。先按版本文件使用 fnm，C 统一安装依赖并验证 `pnpm install --frozen-lockfile`。尖括号由 C 在任务卡中替换，测试脚本须支持按文件或用例过滤、非交互退出和零匹配报错。

| 执行者 | 回报 PASS 前逐条通过 | 必附证据 |
|---|---|---|
| R、A | `cargo fmt --all -- --check`、`cargo check --locked --all-targets`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked --lib <模块过滤器>` | 至少正常、失败和一条边界或竞态用例，断言返回值、实际副作用与清理 |
| F | `pnpm exec svelte-check --tsconfig ./tsconfig.json`、`pnpm run lint`、`pnpm run test:unit <测试文件>`、`pnpm run build` | 类型与可访问性检查、焦点、错误反馈、过期结果、卸载解绑和重复打开 |
| T | 涉及的语言按上两行做静态检查。`cargo test --locked --test acceptance <用例前缀>`、`pnpm run test:ui <用例前缀>`、`pnpm run perf <阶段>` 按卡执行 | 先在可控正确样例上跑通，再注入错误证明断言会失败。生产接线依赖未齐时只签夹具自检，完整用例保持待验 |
| X、V | 在只读候选或隔离副本核对规格条目、命令实录、本机行为和双端契约。V 独立复跑指定命令 | 复现步骤、前后状态、实际与预期、差异分级、脱敏证据定位。无实现写权限 |

每位写者在**自己的冻结快照加本人差异**上自检，避免其他任务的临时状态影响结论。

- [ ] 比较基线与 `git status --short --untracked-files=all`、`git diff --name-status`、`git diff --cached --name-status`。检查未跟踪文件、重命名两端、生成物及锁文件，逐项对照白名单。执行 `git diff --check`、`git diff --cached --check`，新增未跟踪文件另验格式与空白。
- [ ] 边界自检覆盖空输入、失败与取消、外部变更、迟到响应、跨仓隔离中与本卡相关的情形。写路径核对 Git 前后真值，前端核对焦点、选择和草稿，AI 核对请求身份和日志脱敏。公共函数与复杂逻辑有必要的中文说明。
- [ ] 记录命令、退出码、匹配数、通过数和证据。不得用零用例、跳过、重试到绿、放宽规则、模拟成功或未经验证的环境充当 PASS。只读任务无代码检查时明确写“只读”及实际核查范围。
- [ ] 按第 1.4 节回报，立即停止写入。本机必验或本地契约缺一项即 FAIL 或 BLOCKED。异机待签项依第 5 节独立登记。此处“提交”只指交回任务结果。

### 4.2 波次合入门禁（Wave Integration Gate）

由 C 在候选区按顺序执行，每一步留下同一候选摘要。若共享工作区受其他未完成代码影响，先重建独立候选。

1. **收包和互斥**　逐一核对回报、冻结摘要、每包相对基线的增删改与交集，检查用户已有差异、未跟踪项和冲突标记。隔离补丁先做 `git apply --check` 或宿主等价预检。出现共享区漂移或重叠即停，不在集成时猜测语义。
2. **接线与构建**　C 按依赖合入并完成模块声明、Tauri 注册、菜单、store、样式及测试入口。复跑第 4.1 节 Rust 格式、`cargo check`、`cargo clippy`、`svelte-check`、lint 和前端构建。锁文件必须与清单匹配。涉及跨端注册、原生依赖、权限或阶段收口时另跑 `pnpm exec tauri build --no-bundle` 并启动真实桌面程序。
3. **双向 IPC 核验**　`pnpm run test:contract` 与 `cargo test --locked --test acceptance contract_` 共用金样。逐个比对命令名与注册项、参数大小写、枚举、可空值、路径、OID、整数范围、错误码及事件负载。Rust 序列化由 TS 消费，TS 请求由 Rust 反序列化，另测错误输入、乱序、重复终态、取消、关闭窗口释放订阅。至少一条真实 Tauri 调用与对应回传贯通。
4. **定向回归**　运行本波涉及的模块测试、已接通的夹具和相关前序高风险用例。C 对每个用例标记“已通过 / 等指定下游接线 / 失败”，只有事先规划在后续波次的用例可等接线。本波约定必须运行的检查全部通过，跨层冒烟验证一次成功和一次失败。禁止把当前失败项挪到下波。
5. **每波跨平台契约**　C 和 V 按第 5 节执行 B 轨本地检查，核对覆盖数与平台边界，再登记本波新增的异机和硬件待签项。前置波次用可执行的最小契约夹具验证，后续接通生产入口即复验。
6. **交接**　V 对照变更清单和产品边界审校，尤其核查读写隔离、版本推进、认证与数据丢失路径。C 记录候选摘要、子任务、已验与待接线 ID、复验命令和下一波可消费接口。阶段末须清零待接线项，生产路径不得残留桩、空处理或不可达入口。过 Wave 后按第 1.5 节原子记账并完成本地检查点，之后才可进入下一节点。

### 4.3 门禁证据与夹具规范

- **隔离**　每例使用独立临时目录、受控 Git 配置、固定身份与时间、独立分支和应用数据目录。外部进程用第二个 Git 客户端或可控文件写者。远端用本地 bare 仓与 A、B 两个克隆。测试用 Hook、签名、认证和系统废纸篓仅作用于专用样本。AI 用本地可控 OpenAI 兼容 SSE 服务和假凭据，无需上传真实代码。
- **真值**　每次动作前后采集 `git status --porcelain=v2 -z --branch`、`git ls-files --stage -z`、`git diff --cached --binary`、`git diff --binary`、HEAD / refs、未跟踪文件与目标文件字节。按需加 `git ls-files -u`、`git stash list`、`git rev-list --parents --all`、`git ls-remote` 和进行中标记。空 HEAD 显式记录不存在。只读审计时给独立探针设置 `GIT_OPTIONAL_LOCKS=0`，防止探针刷新 Index 干扰对比。
- **可复现竞态**　在“读完快照 / 确认后 / 真正执行前 / 已取消未收尾”设测试屏障，注入外部动作再释放。核对真实 Git、事件顺序、界面和进程退出，禁止只用固定延时碰运气。
- **证据账本**　按 `<候选摘要>/<门禁>/<系统与架构>/<用例>/<轮次>` 在宿主制品区归档。每格含执行者、时间、工具版本、夹具种子、命令或操作、前后状态、期望与实测、耗时、脱敏日志或截图、结论。Tower 与 Turret 的实机步骤采用同一种子分出的两个副本，按操作顺序配对截图、焦点、菜单和 Git 结果。原始凭据、真实私有 Diff 与认证弹窗不得进入报告。审校证据不写进被测仓库。

## 5. 里程碑晋级硬门禁（Milestone Promotion Gates）

**判定规则**　目标矩阵为 macOS 14+ Apple Silicon / Intel、Windows 10 / 11。每个用例按“候选摘要 × 系统与架构 × 子场景 × 硬件档位”拆格。C 在开跑前列出本机必测、双端本地契约、仅异机或远端可验三组，V 校对分母。`10P` 至 `30I` 全程执行以下两轨，五次晋级采用同一规则。

### A 轨 · 当前开发宿主全量实机硬门禁（Host Full Gate）

1. 每波按第 4.2 节实跑可验部分。每道 `G-M*` 在同一候选上执行真实本机桌面构建 `pnpm exec tauri build` 并启动 release 应用，执行 `cargo test --locked --lib`、`cargo test --locked --test acceptance`、`pnpm run test:unit`，按冻结清单逐组跑 `pnpm run test:ui <组>` 和 `pnpm run perf <阶段>`。从 M1.0 起跑齐已启用的全部隔离 Git 夹具和每个本机变体，故障注入也须得到预期结果。M3 再跑安装版本。
2. X 与 V 用宿主 Computer Use 在本机 Tower 和 Turret 两份同种子仓库上逐项配对回放，累计覆盖 U10、U11、U12、U20、U30。AI 仅在 Turret 独验。V 累计实审 Q0、Q10、Q11、Q12、Q20、Q30，任一纯粹工具问题一票否决。性能按第 5.7 节本机真实刷新率实测。
3. 本机必测变体通过数须等于总数且非零，零跳过、零未解决差异、证据齐全才记 `HOST_VERIFIED`，注明系统、架构、实测 Hz 和候选。缺本机 Tower、实机启动、真实夹具、性能样本或独立复核均须修复或补测，不能转入异机清单。

### B 轨 · 异构平台本地契约门禁与远端交付签收（Cross-Platform Contract & Deferred Host Sign-off）

**本地部分每波必过**　C 在 10P 设置以下命令和最小可执行夹具。所有 P、扇出、I 集成和 G-M1.0、G-M1.1、G-M1.2、G-M2、G-M3 均复跑，记录命令、目标、覆盖分支、匹配数、退出码和证据。后续功能扩充同一组。任何本地断言失败、工具实际报出代码错误或零匹配均为 FAIL，不能降为待签收。

| 本地检查入口 | 必过断言 |
|---|---|
| `cargo test --locked --test acceptance contract_platform_` | LF/CRLF、有无末尾换行、中文空格路径、Windows 盘符与反斜杠路径归一。区分平台分隔符和文件名里的字面反斜杠。显示路径可变，Git 路径及字节可往返。M1.2 起重放 Hunk，M2 起加 Line |
| `pnpm run test:contract` | 加载双端完整动作表，逐项对照菜单路径、焦点、启用条件、键位、唯一事件与取消。重点查 Windows Ctrl+Shift+A 为 Stage All、Alt+Shift+A 为 Quick Actions，macOS 对应 Cmd+Shift+E、Cmd+Shift+A。文本撤销优先，后续新增动作不得漏绑 |
| `cargo test --locked --lib platform_args` | 用同一生产参数构造器检查 Windows 每条 git.exe 调用带 `CREATE_NO_WINDOW`（`0x08000000`），macOS 不带该标记且登录 Shell 异步。前台认证和后台禁提示分离，断言路径、argv、进程树取消策略和平台分支选择 |
| `cargo check --locked --all-targets --target <triple>` 或 `pnpm run check:platform-branches` | 宿主正常编译，按可用工具链检查 `aarch64-apple-darwin`、`x86_64-apple-darwin` 和 `x86_64-pc-windows-msvc`。缺目标 SDK 时走下述双分支静态编译，保存覆盖清单。Windows 10/11 共享目标检查，系统验收仍分两格 |
| 从 30P 起 `pnpm run check:packages` | 本地解析工作流，对照目标、版本、Universal 两架构、MSI/EXE、权限、打包参数、产物名及摘要清单。用缺架构、漏包、错版本负例校验，实际本机包另走 e05 |

**静态编译替代路径**　C 在 10P 将 `cfg(windows)` 和 `cfg(target_os = "macos")` 的策略代码与最薄系统调用边界分离。无目标工具链时，检查脚本在隔离构建目录用两套类型化平台适配器编译同源分支实现，逐项比对条件入口、签名、参数与调用覆盖，运行两组夹具。新增分支未覆盖即失败。禁止只搜字符串、伪设内置 cfg、跳过编译或用复制出的另一份逻辑充数。记录实际编译边界，目标 SDK 链接和原生运行另列待验。

**延期部分只影响对应签收**　不具备条件的异构物理机、其他刷新率和需外部权限的 GitHub Actions 运行及其产物验证，逐格写入 `docs/PROGRESS.md` 的 `DEFERRED_CROSS_HOST` 清单，保留最早来源门、最新候选和责任人。例在 Apple Silicon 上，a01 的进程树与 Windows 参数本机必测，Windows 10、11 无黑框实测分别延期。b06 的 Windows GCM 与 U 系列异端原生菜单同理。Windows 为当前宿主时规则对称。不得把已知失败改记为缺机器，不以本机或模拟器结果代签。

| 判定情形 | 调度与交付 |
|---|---|
| A 全绿，B 本地全绿，V 同意，外部缺口逐项登记 | 本机记 `HOST_VERIFIED`，B 本地记契约通过，未实测格仅记 `DEFERRED_CROSS_HOST`。C 按授权范围记录检查点，仅启动范围内的后继。缺异机、另一刷新率或远端权限不阻塞已授权的本机工作 |
| A 或 B 本地失败、证据不足、已知产品缺陷 | 按第 6 节返工，补齐证据后重验。不得用延期抵消失败 |
| 30I 本机完成仍有延期 | 输出本机交付结论和逐格清单，明确跨端验收尚未完成。后续取得设备和授权再按原门复验，保留历史记录，禁止宣称全平台 PASS |

**累计晋级矩阵**　每行包括前面所有已启用的组和其全部变体。每个 U 项只在当前宿主执行本端操作，另一端行为留独立签收格。每行均加 B 轨本地全套。

| 硬门禁 | 自动化用例，含真实 Git 夹具 | 本机 Tower 对照 | 纯粹工具审计 | 性能门禁 |
|---|---|---|---|---|
| G-M1.0 | a01–a16 | U10，另验 AI | Q0 + Q10 | P10 |
| G-M1.1 | a 组 + b01–b09 | 前序 + U11 | 前序 + Q11 | 前序 + P11 |
| G-M1.2 | a、b 组 + c01–c09 | 前序 + U12 | 前序 + Q12 | 前序 + P12 |
| G-M2 | a、b、c 组 + d01–d06 | 前序 + U20 | 前序 + Q20 | 前序 + P20 |
| G-M3 | a 至 d 组 + e01–e05 的本机与本地契约部分 | 安装版全量 + U30 | 前序 + Q30 | 前序 + P30 |

### 5.1 G-M1.0 · 本地闭环

| ID | 自动化夹具与动作 | 必须观察到的结果 |
|---|---|---|
| a01 | 慢登录 Shell、带空格 Git 路径、Windows 子进程、长任务派生孙进程后取消 | 首帧不等待 PATH，后续拿到正确环境。Windows 使用 `CREATE_NO_WINDOW` 且无黑框。UI 可操作，整树退出、输出结束、仓库重扫 |
| a02 | Normal、Unborn HEAD、Detached HEAD 分别打开。空仓暂存、撤销暂存、首提。分离头原地建分支 | 无 HEAD 不崩溃，对空树展示首提。根提交无父。分离头常驻提示，新分支指向原 OID，不强制切走 |
| a03 | 分别由外部 Git 制造 Merge、Rebase、Cherry-pick、Revert 冲突。重开程序，分副本做解决后 Continue、未解决继续、Abort，以及 Git 支持时 Skip | 进度和冲突文件与 Git 相符，可唤起编辑器。成功后标记消失、HEAD 与预期一致，失败仍能继续处理。Abort 与原生 Git 对照，Merge 不伪造 Skip |
| a04 | 路径别名并发打开、同仓双写、外部持有 `index.lock`、写失败或取消后迟到旧读，AI 与高亮同时运行 | 同仓单队列，真实写入不重叠。锁原样保留、可重试。每次终态重读 HEAD / Index，版本不倒退，旧响应丢弃。AI 与高亮不占写锁 |
| a05 | 外部更改 HEAD、index、packed-refs、refs、流程标记、已追踪但被忽略文件。模拟对象目录和未追踪巨型目录风暴、丢事件、切回焦点与手动刷新 | 合并事件后 Git 扫描为准，不监听 objects，不因跳过 node_modules / target 的未追踪噪声而漏报已追踪修改。重复纯读不改 Index |
| a06 | 未追踪、新增、修改、删除、重命名、同一路径同时已暂存和未暂存。复选框、Space、Stage All、Unstage 往返 | 两列状态和半选正确，选中及滚动锚点稳定，未选文件字节不变。空仓可撤暂存，重复动作不造成误提交 |
| a07 | 同一行依次写 A 并提交、写 B 暂存、再写 C。切换基准、忽略空白、快速换文件并让旧响应迟到 | Staged 仅 A→B，Unstaged 仅 B→C。提交树是 B，工作区仍有 C。标题、动作与当前基准一致，过期结果不覆盖 |
| a08 | 分别越过总行数、总字节、超长单行阈值，另测二进制、LFS / Filter、跨行语法与视口跳转 | 首包仅摘要，按 Hunk 分块，超长块继续切片，可追溯全部内容。只读兜底与 Git 一致。Worker 高亮延续语法状态且不阻塞主线程 |
| a09 | 长标题与多段正文、成功提交、pre-commit 改 Index 后拒绝、commit-msg 拒绝、不可跳过的 Hook 失败，分别开关 `--no-verify` | 50/72 只提示，不截断。实时活动与 stderr 可查，失败留全稿并显示新 Index。跳过范围如实说明，不能跳过的错误仍呈现 |
| a10 | 检查普通、Unborn、Amend、空暂存上下文。混入已暂存的模拟敏感文件名、未暂存哨兵、二进制、重命名、删除、多 Hunk 和超预算内容。切换近期标题和凭据状态 | 普通 HEAD→Index、首提空树→Index、Amend 首父→Index，根提交修正用空树。空范围提示，无暗中暂存。只发真实范围，二进制和超预算按统计及均衡 Hunk 处理。设置可持久化，无 Key 回读，首次生成按需读取、变更后失效 |
| a11 | 模拟 Base URL 有无尾斜杠和 `/v1`、跨 UTF-8 字节及 SSE 帧分割、空行、多段正文、成对外层 `gitcommit` Fence、内部或未闭合围栏、连接和空闲超时 | 不重复拼接路径，不出现乱码。仅去匹配的最外层围栏，首条非空行作 Subject，余段保留原换行和内部代码块。超时释放连接并保留草稿 |
| a12 | 分别在首帧前、流中、末帧竞争时停止、手改、再生成、换仓、改 Index 或切 Amend。模拟失败与旧流晚到，未开放入口用状态事件注入 | 底层 HTTP 确实终止，三元身份和草稿修订均校验。每请求唯一终态，无残帧覆盖。停止或失败恢复原稿，手改优先。生成期间可正常暂存 |
| a13 | 拖动窗口改尺寸与位置，分别改左/中/右三栏宽度及提交面板/文件列表上下高度比例。重启、切仓回切，用已离屏坐标和不同缩放的布局样本复现拔屏，模拟旧窗晚写 | 同屏同缩放重开位置、尺寸和各分隔线恢复到逻辑像素取整误差内。不同仓独立，回切不串值，失屏仍可操作，坏值回退。布局仅写应用数据区 |
| a14 | 枚举 macOS Menu Bar 和 Windows 原生菜单动作表，按文本/列表/无仓/忙碌焦点重放菜单、按钮与快捷键。在本机逐项实点已开放动作 | 两张表无遗漏、重复键冲突或空处理，系统保留项有归属。启用与选中态一致，当前窗口只分发一次，输入框撤销不写仓库。后续每门复跑新增动作 |
| a15 | PNG、JPG、SVG、WebP、GIF、ICO 各置 HEAD、Index、工作区三份不同尺寸和体积的样本，切换两基准。另测新增、删除、损坏、超限、SVG 外链和迟到句柄 | 旧/新预览与两侧字节来源相符，分别展示宽高、体积及变化，缺侧标明。无脚本执行或外链请求，超限可控、错误可见、旧预览释放，未写 Index |
| a16 | 用 Git 构造纯 Mode `100644 ↔ 100755`、同 blob 纯重命名、改名同时改内容、图片仅改权限。在支持的基准比较，文件系统不表达执行位时用 Index 和树构造 | 纯变更展示旧/新 Mode 或路径的元数据卡，无虚假文本块或笼统二进制提示。混合变更仍可看内容，文件级暂存往返和实际树一致 |

**U10**　X、V 在同起态样仓中用宿主 Computer Use 依次操作本机 Tower 和 Turret。核对 WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES 顺序、三栏切换、状态出口、树形与扁平、半选、Space、焦点与滚动锚点、右键菜单、文本复制、Hook 面板。拖动窗口与每条分隔线，重启和切仓对照尺寸、坐标、左中右三栏与上下比例恢复。逐层实点本端原生菜单，记录标题、顺序、禁用/勾选、快捷键和活动窗。对照 PNG/JPG/SVG/WebP/GIF/ICO 新旧切换、尺寸与体积、纯权限和纯改名卡，以及混合变更。Stage All 按本端验证 macOS `Cmd+Shift+E`、Windows `Ctrl+Shift+A`。输入框 `Cmd/Ctrl+Z` 优先文本撤销。另在 Turret 独验 `Cmd/Ctrl+Shift+G`、配置、系统凭据、流式预览、停止与手改，AI 不套用 Tower 对照。

**Q10**　核对 a07、a09–a12 的原始输入和输出，禁止静默改草稿、截标题或按文件名过滤。预算由用户控制，近期标题随开关，设置页和日志无密钥，普通 Git 功能不依赖 AI 可用性。核对 a13–a16 的应用目录、窗口路由、图片来源和 Git Mode，禁止将布局写入仓库或用预览替换原始内容。

### 5.2 G-M1.1 · 多仓与同步

| ID | 自动化夹具与动作 | 必须观察到的结果 |
|---|---|---|
| b01 | 添加 / Init / Clone 成功、失败和取消，分组、重启、别名并发打开、两独立仓与 linked worktree | 最近记录与文件夹持久化，失败无假书签。同一工作区只聚焦已有窗，不同工作区保持独立。事件、选择、草稿和 AI 不串仓 |
| b02 | 多层分支名、标签、远端、领先 / 落后 / 分叉状态。单击浏览、双击或右键检出，Fetch 后更新 | 单击不改 HEAD，明确 Checkout 才切换。层级、差值、脏标记和上次 Fetch 时间与真值一致 |
| b03 | 根提交、普通提交、合并提交与同时间戳历史。按 ref 翻页，连按上下键，切换 Parent | 无重复或漏项，完整说明、作者、SHA、父节点和徽标准确。按所选父计算文件与 Diff，旧请求不抢选中 |
| b04 | 原稿勾选与取消 Amend、无新暂存仅改说明、有暂存修正、已推送提示、切换中断 AI、根提交与多父提交 | 原稿可逆，仅改说明保持树，父关系正确。按首父计算生成范围，真实 UI 触发 a12，已推送只提示 |
| b05 | 本地远端 Fetch、Pull Merge、Pull --rebase、普通 Push、无上游 Publish、非快进拒推、冲突后 Continue / Abort | 提交图、远端 OID、Upstream 与 Git 对照一致，Fetch 不改工作区，拒推不升级强推。冲突回到正确状态横幅 |
| b06 | 受控 SSH Agent、Askpass、Windows GCM、GPG / SSH 签名、LFS 与本地 Hooks，模拟前台认证允许、拒绝和取消 | 遵循 Git 配置，合法交互可达，签名按测试身份核验。拒绝或取消后有输出、无残留进程，不污染用户配置 |
| b07 | 分支新建、重命名、删除、Checkout、Merge、Rebase，另测脏文件会被覆盖和分支冲突 | 引用与工作区和原生 Git 对照相同，失败留原改动，冲突可恢复，无暗中清理 |
| b08 | 用限速本地传输真实 Clone，另回放 stderr 回车、分片、阶段切换和无百分比流。在接收中、解析中、完成边界取消，覆盖失败、已有非空目录、链接替换及外来文件 | 传输未结束已显示阶段与正确百分比，未知总量不伪造。取消整树退出后只清本次自建半成品，普通取消无残留，归属存疑保留并提示。原有路径不受损，成功才登记一次，迟到事件无效 |
| b09 | 隔离全局配置和两个仓库，分别读取/更改/清除 `user.name`、`user.email`、`commit.gpgSign`。切仓重开、提交并验签，覆盖未设置、取消、只读、部分失败和未知字段 | `git config --local` 回读、实际作者与签名符合选择，未设值显示继承。仅指定字段变化，失败逐项显示实况。另一独立仓、全局与系统配置、工作区文件和 Index 无附带变动 |

**U11**　对照本机 Tower 的 Bookmarks 文件夹、快速切换、同仓前置、双窗与 macOS 系统标签页兼容性。验证 Open Quickly 为 `Cmd+Shift+O` / `Ctrl+O`，分支单击与双击、历史详情 / Parent、Amend、Pull 选项与 Publish 引导，确认真实前台认证未被静默策略吞掉。用慢传输并排核实 Clone 阶段、百分比、取消时机、半成品和失败反馈。切两仓对照身份、邮箱、签名开关、继承与回读，核实真实提交结果。

**Q11**　对仓库身份设置逐次审计 argv、配置来源及前后文件清单。**仅通过 `git config --local` 修改用户指定的标准 Git 配置项**（`user.name`、`user.email`、`commit.gpgSign`），禁止直接改写 `.git/config`、写全局或系统配置、添加私有键、改签名格式或密钥。**绝不在用户仓库工作区写客户端私有文件**。书签、布局和偏好仅在应用数据区。Clone 不误删既有数据，浏览分支不写引用，Amend 风险提示不封锁合法操作，无自动强推或认证策略改写。

### 5.3 G-M1.2 · 精细暂存与安全同步

| ID | 自动化夹具与动作 | 必须观察到的结果 |
|---|---|---|
| c01 | 半选文件交替切换 Unified / Split、两种基准和 Ignore Whitespace，混合纯增删、长行及左右行数不同的区段 | 左右共享虚拟对齐行，空占位无操作能力。Unstaged 只呈现 Stage / Discard，Staged 只呈现 Unstage。忽略空白时前后端均拒绝局部写，恢复原始 Diff 后才可用 |
| c02 | LF / CRLF × 有 / 无末尾换行 × 增删改，覆盖空格、中文、特殊路径、相邻 Hunk、文件首尾和不同 Git 行尾配置。逐块往返 | Stage 用 `git apply --cached`，Unstage 用 `git apply --cached --reverse`，Discard 用 `git apply --reverse`。保留路径及无换行标记。Index blob 与工作区字节分别符合 Git 对照，未选块不变 |
| c03 | 选块后、入队等待时和写前分别由外部 IDE 同长度改写、换行、改名或删除，另由外部 Git 改 Index / HEAD，并注入 apply 失败 | 队列内以原始来源重验，不能只看 mtime 或大小。过期拒写、重扫并刷新 Diff，旧选区失效。apply 失败不降级全文件覆盖，不丢外部内容 |
| c04 | 已跟踪文件 Discard 确认与取消、未跟踪文件丢弃及废纸篓失败。精确路径、扩展名、目录 Ignore，含转义、已跟踪文件、已有规则和无尾换行 | 取消零写，未跟踪文件可从系统废纸篓恢复，失败不永久删除。只追加预期规则，不吞原行，已跟踪项提示先移除追踪，不擅自 untrack |
| c05 | Stash 创建含 / 不含 `-u`、列表与预览、Apply、Pop、Drop。插入另一条 Stash 使序号变化，制造 Pop 冲突 | 原分支、时间、备注和文件 Diff 正确。Apply 保留条目，Pop 成功才移除，冲突不丢备份。Drop 校验目标身份，不误删其他项 |
| c06 | 历史 Checkout、建分支 / Tag、复制 SHA、Revert 成功与冲突、Soft / Mixed / Hard Reset 各用独立副本 | Checkout 分离头状态正确。Revert 新建反向提交或可继续 / 中止。Soft 只动 HEAD，Mixed 同步 Index，Hard 同步受影响工作区。取消不写 |
| c07 | A 确认远端目标 ref 在 OID X，B 推到 Y，A 再 Fetch 使跟踪引用变 Y，最后执行原强推。另测远端未变、目标换名与用户取消 | 实参固定为 `--force-with-lease=<ref>:<expected_oid>`，此处期望值仍为 X。过期必拒且远端仍为 Y，未变可成功，换目标须重新确认。不得改用裸 lease、`--force` 或自动重试 |
| c08 | 两个 bare 远端分别 Add、单独 Edit Fetch URL 与 Push URL、恢复 Push 继承、Rename、Prune、Delete。制造同名、失效 tracking、旧配置、取消和认证拒绝 | 比对 `git remote -v`、本地配置、tracking refs、upstream、左右差值及真实 Fetch/Push 目的地。更名同步，Prune 只清指定失效追踪分支，删除不动远端实体或其他 remote。失败显示实况，取消无写 |
| c09 | 从历史和 TAGS 创建轻量、附注、GPG/SSH 签名附注标签，单击浏览及 Checkout。分别推单个、Push Tags 全部、本地删除、指定远端删除，覆盖同名分支、重名标签、变旧目标、拒推、部分成功与取消 | `git cat-file -t`、解引用 OID、说明、`git verify-tag`、本地 refs 及两端 `git ls-remote --tags` 与预期一致。检出进入分离头。本地/远端删除不串侧，推送不夹带分支，不改另一远端，逐 ref 呈现结果且无自动强推 |

**U12**　同样仓逐项对照 Tower 的 Split 对齐、Hunk 头动作、忽略空白、文件右键菜单、路径复制、Finder / Explorer、外部编辑器、Stash 三栏预览与 Apply / Pop / Drop、历史右键菜单、三种 Reset 说明、危险确认与强推失败反馈。逐项对照 REMOTES 的 Add、分别编辑 Fetch/Push URL、Rename、Delete、Prune，及 TAGS 的轻量/附注、签名、检出、分开删除本地与远端、单个和全部 Push Tags。记录默认目标、确认范围、拒绝与取消后焦点和列表锚点。

**Q12**　审阅 Patch 输入至实际 argv 和 stdin 的完整链路，确认无文本重编码、旧块误打、永久删除兜底或隐式移除追踪。检查确认记录到实际推送参数一一对应，后台刷新不能更换用户确认的 OID。核对 c08、c09 从对话框到真实端点和 ref 的映射，禁止把 Prune 扩大为删除标签、把本地删除扩至远端、跨目标重试或隐藏部分失败。

### 5.4 G-M2 · 交互与恢复能力

| ID | 自动化夹具与动作 | 必须观察到的结果 |
|---|---|---|
| d01 | 点选单行、连续 / 离散多行、跨 Hunk 拖选、混合增删与占位行。在双基准、两视图逐行重跑 c01–c03 | Stage Lines / Unstage Lines / Discard Lines 只作用于所选真实行，半选态及剩余差异准确。忽略空白禁写，外部保存使选区失效 |
| d02 | 多分支交叉、合并、跨页、快速更换消息 / SHA / 作者 / 文件路径过滤，File History 与 Blame | 父边、泳道与提交图一致，分页无断线。过滤无旧结果回流，文件历史与逐行归属和 Git 对照一致 |
| d03 | 分支→分支、本地分支→远端、远端→本地、Commit→分支、Working Copy→Stashes、Stash→Working Copy。另测无效落点、移出窗口、取消 | 分别确认 Merge / Rebase 方向、Publish 并追踪、同名跟踪检出、目标分支 Cherry-pick、创建和 Apply。每次只执行一个动作，取消无写入 |
| d04 | Commit、Amend、Merge、三种 Reset、切分支、删分支、Drop Stash、文件 / 块 / 行 Discard 后撤销。插入外部文件、Index 或引用二次修改 | 无冲突时按操作恢复引用、暂存和受影响内容。二次修改先展示恢复预览，取消保留新内容，确认时重验。输入框撤销不触发仓库命令 |
| d05 | 关闭 / 开启定时 Fetch、调整间隔、断网、认证失败、慢请求重叠，再用真实后台任务重跑 c07 | 关闭后无定时请求，后台 `GIT_TERMINAL_PROMPT=0`、无交互弹窗与挂起。成功更新两处差值，失败静默标记，前台认证不受影响，lease 仍拒绝过期写入 |
| d06 | 脏工作区切分支、Pull 两种策略，分别开关 Auto-Stash。制造主操作失败、恢复冲突、中止和已有其他 Stash | 仅勾选才自动贮藏。成功恢复本次改动，失败保留可定位的恢复条目和冲突出口，其他 Stash 不变，不重复应用 |

**U20**　对照本机 Tower 的行号热区、拖选反馈、幽灵标签、落点高亮、方向确认、快捷撤销、恢复预览、过滤栏、File History / Blame 和 Auto-Stash 勾选。当前宿主连续按键和跨栏拖动后检查焦点、鼠标捕获释放及文本编辑优先级。

**Q20**　验证拖拽仅用 Pointer Events 和 Runes，不调用 HTML5 原生拖放。预览前后均检查外部修改，不静默覆盖，不把本地撤销扩展成远端强推。定时同步与自动贮藏服从设置及本次选择。

### 5.5 G-M3 · 高阶工作流与安装版

| ID | 自动化夹具与动作 | 必须观察到的结果 |
|---|---|---|
| e01 | 带上游的未推送序列分别重排、Squash、Fixup、Reword、Edit、Drop。确认前外部推进 HEAD，执行中制造冲突 | 对比提交顺序、父关系、树和说明。Edit 可暂停继续，冲突可 Continue / Skip / Abort，过期计划不执行，Abort 后原引用可核实 |
| e02 | 对同一对分支分别制造 Merge 与 Rebase 冲突，文件级和区块级选边，混合手改。外部工具正常退出、失败和取消 | 界面隐藏原始冲突标记，随流程动态标明实际分支与提交，不能固定套用 Ours / Theirs。只改变选定区块，回读内容和未合并索引，外部程序退出不等于已解决 |
| e03 | 本地子模块添加、初始化、更新、检视版本、存在脏子模块时操作。书签跨文件夹拖动、重开 | 超级项目 gitlink、子模块实际 OID、脏状态与 Git 一致，不暗中清理。书签分组持久化且不改仓库 |
| e04 | 快捷动作搜分支与 Commit、触发同步、打开设置，输入中取消或切换仓库，切换系统主题 | 动作绑定当前仓库，取消无副作用，焦点恢复。明暗两套 Token 覆盖三栏、Diff、弹层、错误与禁用态 |
| e05 | 分三格验同一候选。A 跑本机真实安装包安装、升级、卸载。B 本地核对 GitHub Actions 矩阵、版本、目标及产物清单。外部格验证远端 Universal `.dmg`、`.msi` 和 `.exe` 的校验值、架构与实机安装 | 本机安装后能启动、重开书签、打开仓库、暂存、提交、同步及模拟 AI，升级保留配置，卸载不动仓库。B 本地负例能检错。未运行的远端包、另一 Mac 架构与 Windows 10/11 各自按 DEFERRED_CROSS_HOST 登记，补验前不得合报通过 |

**U30**　对照 Tower 的变基排序、拖叠与右键、冲突来源和外部合并工具、书签拖组、子模块、Quick Actions 菜单及键盘焦点。快捷键为 macOS `Cmd+Shift+A`、Windows `Alt+Shift+A`。在本机安装版完整重走 U10、U11、U12、U20，检查深浅色、本端原生菜单与双端动作表。

**Q30**　历史改写须以确认时的步骤和真实来源为准，禁止暗改选边、隐式清理冲突或伪造完成。审查产物未夹带真实配置、令牌、私有样仓或调试凭据。构建成功、安装验收和对外发布分别记录。

### 5.6 共用纯粹工具审计 Q0

V 在每个里程碑对**全部已交付入口**同时做代码追踪与故障注入，逐项记录入口、调用链、用例和结论。风险提示允许用户作选择。拒写必须能解释为 Git 真实约束、来源已失效、缺少必要确认或规格明确要求的保护。

| 审计项 | 检查方法与一票否决条件 |
|---|---|
| 忠实呈现 | 用超长 Subject / Body、模拟 `.env`、锁文件、已跟踪忽略文件和超长行做哨兵。擅自截断、硬编码文件名黑名单、暗藏路径、整块悄悄丢失即失败。区分可展开的显示分块、用户预算内 AI 摘要与真实 Git 写入 |
| 单一写入口 | 从按钮、菜单、键盘、拖动、后台任务追至规范 gitdir 注册表和同仓写队列。禁止并发裸写 Index、删除 `index.lock`、绕道直接覆盖引用、拼接 Shell。使用独立 argv、路径分隔与字面路径处理，验证特殊字符和前导短横线 |
| 读写隔离 | 只读探测设 `GIT_OPTIONAL_LOCKS=0`，禁止隐式刷新 Index。若将来采用 git2-rs，仍须显式使用 `DiffOptions::update_index(false)` 等只读设置。重放锁占用和外部改写，确认真实 Index、HEAD、文件及版本有据可查。AI、语法高亮不占写锁，外部锁只提示重试 |
| 无侵入与可恢复 | 对比打开前后仓库文件清单和配置。禁止写客户端私有文件，用户明确触发的 Git 操作及 Ignore 等预期变更单独列明。失败和取消不得吞错、丢稿、删除恢复数据或伪造完成 |
| 桌面行为 | 输入框、Diff 文本、Commit 详情按规格可复制，控件区无误选、浏览器默认菜单和回弹。菜单、快捷键、拖动与按钮共享能力检查，长操作可见、可取消且清理进程树 |

### 5.7 中大型仓库性能基线与分阶段门禁

规格第 4 节给出工程目标，尚无双端实测基线。**以下采样方式、分位数和量级上限是本计划的初始验收口径**。C 在 10P 固定测法和当前机型，在本机首个可测版本记录首版实测。其他宿主首次实测时分别建档，新增指标在首次引入时冻结。不得把性能较差的首次实测直接当作通过线，也不得因本轮失败临时调宽阈值。

- 使用固定种子构造 **10,000+ 次提交且同时有 500+ 个工作区变更文件** 的同一仓库，含分叉、合并、不同暂存状态、文本、二进制与超长行。固定可重复的暂存内容、AI 预算、窗口尺寸、缩放、刷新率和机器电源状态。记录机型、系统、Git、WebView、构建版本和数据集摘要。
- 使用 release 构建，无调试器。区分进程冷启与热操作。冷启在当前宿主每场景独立退出后运行 20 次，热操作预热 3 次后采样 30 次。保留原始值、p50、p95、最大值和失败次数。滚动在本机实际档位连续 30 秒、重复 3 次，留帧时间轨迹与录屏。最终按平台单独判定，不能用平均值抵消某一端的失败。
- 每项既要过下表绝对目标，也要对照同机冻结基线。已有耗时、帧间隔、内存和体积指标相对基线劣化超过 10% 时阻塞，定位后以同条件复测。新增指标首次无历史比较时仍须过绝对目标。指标或设备变化需事先记录原因，并跑新旧候选校准，经 C 与 V 审核。改变产品目标需用户确认。

| 首次启用 | 场景与计时边界 | 放行条件，后续累积 |
|---|---|---|
| P10 | 进程启动至上次工作区已绘制且可响应操作。外部保存并立即回焦至列表和所选 Diff 显示新版本 | 冷启 p95 `< 500 ms`，外部刷新 p95 `< 200 ms`，无慢 Shell 阻塞、无漏刷 |
| P10 | 点击生成至本地 Index 提取与预算裁剪完成，另测模拟首个可显示文本到渲染。单仓静置 60 秒后采 30 次进程组总内存 | 本地处理 p95 `< 50 ms`，不混入网络与凭据授权等待。首个可显示文本下一绘制帧呈现。Rust + WebView 合计以 80–150 MB 为目标，空闲 p95 `≤ 150 MB`，更低可过 |
| P11 | Bookmarks 冷启与单仓切回，10,000 条基础历史快速翻页和键盘连选 | Bookmarks 沿用冷启目标，历史滚动达到下述帧标准，零错选或过期详情。基础列表结果不能替代 P20 |
| P12 | 500+ 变更下的半选 Split、超大 Diff 展开及快速切换 | 首包只有统计摘要，后续单包不超过冻结的分块字节上限。滚动符合帧标准，左右零漂移，切换后旧帧零覆盖 |
| P20 | 10,000 条带彩色拓扑的历史连续滚动、过滤后滚动、行拖选和后台 Fetch 同时刷新 | 本机实测档位达到帧标准。无白屏、跳行、断线和重复动作，复测 P10 刷新时限 |
| P30 | 在本机最终安装版重跑前序，记录本机安装包字节与组成。其余产物在实际签收时分别测量 | 前序全部达标。规格约 10 MB 级按每个安装包暂定 `≤ 15 MB` 验收，本机原生包、Universal 与两种 Windows 包按实际产物分别计量，裸二进制不得代替安装包 |

**帧标准**　以当前显示器实际稳定刷新率为准。用系统显示模式与原生帧轨迹核实并记录，固定本次测试档位，不得用模拟刷新或调低档位掩盖回退。有效帧率至少为目标的 95%，p95 帧间隔不超过 `1.1 × 1000 / Hz` 毫秒。60 Hz 对应至少 57 fps、约 18.33 ms，120 Hz 对应至少 114 fps、约 9.17 ms。白屏、可见跳动或错位任一次即失败。单机只有 60 Hz 或只有 120 Hz 时，A 轨以当前实际档达标放行，另一档写 `DEFERRED_CROSS_HOST`。禁止跨档外推或因无另一档设备停止开发。

## 6. 失败回退、续跑与最终交付（Gate Failure & Rollback Protocol）

### 6.1 本机失败与重验

1. **分流并保全**　A 轨或 B 轨本地必测失败，C 将相关卡或波次记 `FAILED`，门禁写 FAIL。仅当前宿主必需的环境、权限、样仓、Tower 或必要决策确实缺失时标注 BLOCKED 原因。立即原子写账，保留上一绿灯 SHA，唯一指令指向本节点修复或复验。停止依赖派发，允许安全的同波无关任务完成。异机、异档、外部流水线资源缺席只走第 5 节延期清单，绝不触发本条停机。
2. **保全与定位**　记录首次失败命令、核心错误、平台、最后通过基线、冻结摘要、实际差异、夹具种子、操作顺序和最小复现。比较“基线单独运行 → 基线加单包 → 合入候选”，区分实现、接口、集成顺序、夹具与环境。竞态保存事件时间线和请求身份，性能保存全部样本。
3. **局部返工**　C 仅向原 owner 重新授予最小写集和失败断言。共享契约问题由 C 串行修订并通知所有消费者，重算受影响任务。测试缺陷由 T 修订并证明错误版本仍会被捕获，V 独立复核。不能通过删测试、改阈值、吞错误或关闭保护消除失败。
4. **安全回退**　隔离区放弃纳入失败差异，从最后通过的冻结快照重建候选，只重放已验证且独立的包。共享区仅在确认归属、内容仍匹配且不会覆盖用户修改时撤出本波差异，否则保留现场并改用隔离区。禁止 `reset --hard`、全仓清理、误删用户锁和自动重推。测试仓按种子重建，真实用户仓库只保全与报告，未经授权不做恢复性写入。
5. **升级与解阻**　误写文件或引用、丢稿、凭据暴露、绕过 lease 或锁保护立即停止相关写入及全部依赖波次并升级给 C。跨模块争议、同一失败两轮定向返工仍未解决，由 C 和独立 V 联合复现。涉及用户数据处置、重大方案变动或规格冲突，列明影响、选项和建议后请求用户裁定。
6. **重新放行**　原 owner 先过 Exit Gate，C 复跑失败用例、相邻边界、所有受影响消费者及 Wave Integration Gate。若已到晋级点，V 在新候选上重新执行该里程碑完整门禁。所有本机必验项和本地契约恢复、根因与修复对应、证据齐备并更新异机清单后，C 才按检查点协议发布新基线并恢复派发。

### 6.2 收口与跨端签收

每次收口先将下列记录写入 `docs/PROGRESS.md` 对应行，证据本体留在宿主制品区。过门后执行第 1.5 节的原子记账、本地提交、回填与续派，发生 `/compact` 或换宿主一律先三步校准。同一版本的本机证据可追溯，不能代替新宿主实测。

```text
阶段 / 波次 / 卡与写集 / 候选摘要 / 冻结版本及摘要 / 本机系统与 Hz / 通过数与总数
Tower 配对证据 / Git 真值 / 纯粹工具审计 / 性能与回归差异 / B 本地命令和编译边界
HOST_VERIFIED 范围 / DEFERRED_CROSS_HOST 条目 / 返工与复验 / V 意见 / C 结论
事务 ID / 本地检查点 SHA / 下一波次唯一启动指令
```

**30I 最终交付**　C 核对全表 32 个波次、84 张卡与五道晋级门，核实无未回收写权限、待接线或本机失败。汇总本机系统、架构、实测刷新率、构建及安装证据、最后绿灯 SHA、可复跑命令、V 意见。下表按实测拆行填入账本并输出给用户，同一平台的本地包和远端包分别签收。G-M3 事务封存后唯一指令设为 `END 30I`，不为等待外部资源继续空转。

| 最终验收格 | 后续签收动作与回执 |
|---|---|
| macOS 14+ Apple Silicon、Intel 各一格 | 对 Universal DMG 检查版本、摘要与两架构，分别在原生机器安装、启动、升级、卸载。覆盖异步 PATH、菜单与窗口、Keychain、签名、本端全量夹具和 U/Q/P |
| Windows 10、11 各按 MSI、EXE 分格 | 核验包和安装生命周期、WebView2、无黑框与取消、GCM / Credential Manager、路径与换行、快捷键、菜单、本端全量夹具和 U/Q/P |
| 每个系统和设备的 60 Hz、120 Hz 分格 | 保存真实刷新率、基线、原始帧轨迹、录屏和 P10–P30 适用指标。缺档保留待签，禁止推算实测结果 |
| GitHub Actions 每个实际产物 | 获授权后核对运行 ID、源提交和候选摘要、构建日志、版本、架构、产物校验值，再按上列平台重做 e05 与安装版验收。远端任务成功与产物实机通过分别记录 |

本机当前已验格标 `HOST_VERIFIED`，未实测的异机构建、UI、硬件或远端产物各标 `DEFERRED_CROSS_HOST`，附缺口、执行人、步骤和所需权限。后续由目标宿主 V 独立执行，C 按实际候选、实测环境和证据更新对应格并保留原延期历史。失败记 FAIL 并重开关联卡，版本不同须重验受影响项。仅同一交付候选的全部目标取得真实签收后才能声明跨端验收完成。任何结论均不授权推送、发布或分发。
