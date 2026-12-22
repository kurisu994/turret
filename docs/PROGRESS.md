# Turret 长任务进度
运行 ID = turret-11p-run-001    序号 = 15    更新时间 = 2026-12-22T11:05:00Z
工作区 / 分支 / 初始 HEAD = /Users/kurisu/develop/workspace/turret / main / 3b805c5 (基线 G-M1.0)    存量差异摘要 = 11P (M1.1 串行前置契约冻结) 已完成 R2（2 轮上限）全部 11 项本地门禁全绿（Rust 358 passed/0 failed/1 ignored，前端 276 passed：unit 225 + contract 21 + ui 30），Codex R2 终验 FAIL（残余 0 P0 / 6 P1 / 12 P2）
宿主 / 架构 / 屏幕档位 / 工具链 = macOS 27.3 (26C62) arm64 / 主屏 5120x2880 (UI 2560x1440 @ 60.00Hz) + 副屏 1920x1200 @ 60.00Hz / Git 2.54.0 (Apple Git-157), Node v24.12.0, pnpm 12.30.1, rustc/cargo 1.100.1, Tower 18.6 (573)
当前活跃阶段 = M1.1    当前波次 = 11P    子步骤 = R2（2 轮上限）11/11 本地门禁全绿、Codex R2 终验落盘（FAIL，残余 0 P0 / 6 P1 / 12 P2 登记）并完成 11P 小步提交与 origin/main 推送
当前冻结契约版本 = v10P-3    冻结清单 SHA-256 = d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d
最近一次绿灯检查点本地 Git Commit SHA = 3b805c5（G-M1.0 完成点；11P 提交 SHA 见 TX-11P-001 与 Git 历史）
检查点事务 = TX-11P-001 / 11P Wave Integration Gate / 3b805c5 / 11P 小步提交 / CAPPED_R2_COMMITTED

## 冻结清单
| 相对路径 | 类型与版本 | 文件 SHA-256 | 样例或接口定位 |
|---|---|---|---|
| docs/PROJECT_SPEC.md | 输入 / 规格基线 | 01412aed6d40884d7fc76405a50291ba983d450ba245ed58e25f151872f4c506 | 产品需求与架构规范（只读基线：`PROJECT_SPEC.md §1–§6`） |
| docs/IMPLEMENTATION_PLAN.md | 输入 / 实施计划 | 6f137bf8452959676b32b4ffc157393c775eb67371f09a9b4cb7a27ebf63037b | 多子代理实施计划（只读基线：`IMPLEMENTATION_PLAN.md §1–§6`） |
| .gitignore | 10P 冻结 / v10P-3 | 604f82f80d39950dee807ab83ae6897a09e29c2c021a1dc9f195498738fdca2a | `IMPLEMENTATION_PLAN.md §1.5` 忽略清单（保留 `docs/PROGRESS.md`） |
| .node-version | 10P 冻结 / v10P-3 | 38d8d1f43fc6a2759abe574ea7a05eae49e3b894110006ec85dba94603c5e226 | `IMPLEMENTATION_PLAN.md §1.2, §4.1` Node 24.12.0 版本锁定 |
| index.html | 10P 冻结 / v10P-3 | 93db0ebdf7ba76388f96a5bc8888cda6f069c87d1fa34e8fd29a45f283d710f0 | `IMPLEMENTATION_PLAN.md §2` 前端 HTML5 挂载入口 `#app` |
| package.json | 10P 冻结 / v10P-3 | 77dc15348f461d8a278d1b3435a333c2bdaf02feab881aef75bddf4c6a26703a | `IMPLEMENTATION_PLAN.md §1.2, §4.1` 依赖与 `check`/`lint`/`test:*`/`perf`/`check:platform-branches` 入口 |
| pnpm-lock.yaml | 10P 冻结锁文件 / v10P-3 | dbedfb1f39aa5d187a86a88913fef6529e0ece0641edd5f826317ea4e0129c12 | `IMPLEMENTATION_PLAN.md §1.2, §4.1` 已生成 pnpm 锁文件（已实跑锁文件门禁并回填 SHA-256） |
| scripts/check-platform-branches.mjs | 10P 冻结 / v10P-3 | faad0e9acae769570d21356114ef751c426e5832937ddea26833ed5dfa9bbe04 | `IMPLEMENTATION_PLAN.md §5` B 轨图标、全量 `src-tauri/` `(file, cfg, item)` 三元组双向差集与断线故障注入门禁 |
| scripts/lint.mjs | 10P 冻结 / v10P-3 | e49ed892fc26670d9ec6cdd3c137e0cbc51a0a5988850a016d24845e48b3fe14 | `IMPLEMENTATION_PLAN.md §4.1` 静态规范检查（POSIX 相对路径、禁 `as unknown as`、越层导入、非法事件名） |
| scripts/perf.mjs | 10P 冻结 / v10P-3 | 1c5072551eff911e5c629ae01a42e0520e87c3a46ea5129fc31acb351a08ac1e | `IMPLEMENTATION_PLAN.md §4.1, §5.7` 性能门禁入口（`10P` 完整宿主基线 exit 0，`P10`/`G-M*` 未采样正式阶段 exit 1） |
| src-tauri/Cargo.lock | 10P 冻结锁文件 / v10P-3 | 45552d7bf553af1172862eaa4122f90e8698198d9c12742e4c1bb4aaf5543492 | `IMPLEMENTATION_PLAN.md §1.2, §4.1` 已生成 Cargo 锁文件（已实跑锁文件门禁并回填 SHA-256） |
| src-tauri/Cargo.toml | 10P 冻结 / v10P-3 | c2e58044e1819ed1a0aa0b79b5609d191cc59bacabbd2e6d0d4245acf1d6008b | `PROJECT_SPEC.md §5` & `IMPLEMENTATION_PLAN.md §1.2` Rust/Tauri 依赖清单（`rust-version = "1.92"`） |
| src-tauri/build.rs | 10P 冻结 / v10P-3 | 6aeeab41bc35efde4e3c2b644a6248f7fc06d24ae30b75c0d33491cbb0c1fa31 | `IMPLEMENTATION_PLAN.md §2` Tauri `tauri_build::build()` 构建脚本 |
| src-tauri/capabilities/default.json | 10P 冻结 / v10P-3 | a00e62815a93b2f75d064c4173abbeab04e0542f039f1b68f3c91f2f3a151508 | `IMPLEMENTATION_PLAN.md §1.2, §2` 主窗口最小权限能力 |
| src-tauri/icons/.gitkeep | 10P 冻结 / v10P-3 | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 | `IMPLEMENTATION_PLAN.md §2` 图标目录占位 |
| src-tauri/icons/icon.ico | 10P 冻结 / v10P-3 | 98952d16347ed212564eae23979cd34f24e63affd4daf10f49bab261bd78b64c | `tauri.conf.json bundle.icon` Windows 多尺寸图标（32x32 + 128x128 RGBA） |
| src-tauri/icons/icon.png | 10P 冻结 / v10P-3 | 35960033849126c0655e035f25b11e2f39c80ee2e538d9016bf5729011ea8496 | `tauri.conf.json bundle.icon` macOS/通用应用图标（128x128 RGBA） |
| src-tauri/src/ai/mod.rs | 10P 冻结 / v10P-3 | c607e07a7d284ce5b882365365d8b612f5915331d747575083a81e667f340a5b | `IMPLEMENTATION_PLAN.md §3.1` AI 模块未接入入口 (`ai::not_implemented`) |
| src-tauri/src/git/mod.rs | 10P 冻结 / v10P-3 | 1df7868e67166168bea93d072ce164705104dfe556a3b026f5dc7404963290d6 | `IMPLEMENTATION_PLAN.md §3.1` Git 模块未接入入口 (`git::not_implemented`) |
| src-tauri/src/ipc.rs | 10P 冻结 / v10P-3 | 3c7c99a3632066a1fe0c66504e4f7bcc7ff49b81bd9ca66b0ce15dc0b4461a77 | `IMPLEMENTATION_PLAN.md §1.2, §3.1` IPC DTO、三栏比例与 900px 钳位、`AppError` 重扫版本、全覆盖脱敏与 `app_bootstrap_with_data_dir()` |
| src-tauri/src/lib.rs | 10P 冻结 / v10P-3 | 9b4bd8d6ae72736421552f6a15f46acab8ddf7407bac2e475fa373c4d97e3f6f | `IMPLEMENTATION_PLAN.md §2, §3.1` 单宏权威 `REGISTERED_IPC_COMMANDS`、`ai_generate_commit_message(request, on_event)` 与 `TURRET_IPC_SMOKE=1` 真实 Tauri 冒烟 |
| src-tauri/src/main.rs | 10P 冻结 / v10P-3 | f78f0443b7628fcfd1a050539ab270d89f92306f0451333d6bd9406c00a1ea3b | `PROJECT_SPEC.md §5` 桌面二进制入口 (`turret_lib::run()`) |
| src-tauri/src/platform.rs | 10P 冻结 / v10P-3 | e8da0aa5ce5a3b3fa221c79abda9bec4c4a88f543ac073d7d7c73b86779bf094 | `PROJECT_SPEC.md §3.3` & `IMPLEMENTATION_PLAN.md §3.1, §5` `WindowsFlagsSink` 共用生产策略、`\\?\UNC\` 路径规范化与 `GitRawPath` |
| src-tauri/src/thresholds.rs | 10P 冻结 / v10P-3 | 52ca9411b59bf235af4056da0163d83a4cc6760819f3de21c40280888281daba | `PROJECT_SPEC.md §3.2` & `IMPLEMENTATION_PLAN.md §3.1` `evaluate_diff_limits()` / `evaluate_chunk_limits()` / `count_line_chars()` |
| src-tauri/tauri.conf.json | 10P 冻结 / v10P-3 | 073a7f652eede4f75149d95a975d57e186b1e2b11555ab6aa259d2bf671cf33e | `IMPLEMENTATION_PLAN.md §1.2, §2` Tauri v2 窗口（`minWidth: 900`）、构建入口与 `bundle.icon` |
| src-tauri/tests/acceptance.rs | 10P 冻结 / v10P-3 | f10a4907b836202e9e2d9ec58cab5a798080401c9777fd169069f3c1b95a5a0d | `IMPLEMENTATION_PLAN.md §4.2, §5` 消费共享契约金样的 Rust 跨端校验、900px 比例换算与双向 IPC 冒烟测试 |
| src/App.svelte | 10P 冻结 / v10P-3 | 16c18cd867d283ba0e2844b878d553cfb9d49009f623c4366859ccb787bdc8b7 | `PROJECT_SPEC.md §2.1, §3.2` 三栏比例布局（900px 防裁切）、Working Copy 分栏、收紧右键/复制策略与统一 Token |
| src/app.css | 10P 冻结 / v10P-3 | b913f3539b75ce3004f74fb51215bdcbccdb0fcf1869eac81440de439c53180d | `IMPLEMENTATION_PLAN.md §1.2, §2` 明暗主题、三栏比例 CSS 变量与字号/间距/宽度 Token |
| src/lib/actions.ts | 10P 冻结 / v10P-3 | 5be451eac0f4f4143d7f1222de1cc450648edf03cc00aa088acf1308dc622966 | `PROJECT_SPEC.md §2.1` & `IMPLEMENTATION_PLAN.md §1.2` `ACTION_CATALOG`（43 项）与无 `.` 合法 `eventId` |
| src/lib/ipc.ts | 10P 冻结 / v10P-3 | e684d51080726949a781a41f608bdea6fc73b6184a0978b6fd6e9a10aebbb80e | `IMPLEMENTATION_PLAN.md §1.2, §2` TS IPC DTO（含 `onEvent`）、安全 `createIpcChannel()`、三栏比例与 `resolveLayoutColumnWidths()` |
| src/main.ts | 10P 冻结 / v10P-3 | 9a8df72944d0d5f04a79bdfa252fe044e344497b6b34d6b47b12c6b0891681cc | `PROJECT_SPEC.md §3.2` 前端入口与 `shouldAllowContextMenu()` 统一右键策略 |
| src/stores/actions.svelte.ts | 10P 冻结 / v10P-3 | 882c36c66fce4832aff980e041086e237fd767b3a5571f236ca0c23c7594e2ec | `IMPLEMENTATION_PLAN.md §1.2, §2` 处理器强约束、视图互斥与焦点优先级 Runes Store |
| src/stores/repo.svelte.ts | 10P 冻结 / v10P-3 | 134e074ed1a9dde88eadc3bef69e4db3d8925b0984ee227786dedd809b18d903 | `IMPLEMENTATION_PLAN.md §1.2, §2` 严格 ping 校验、不倒退版本守卫与活跃 Diff 请求防护 |
| src/vite-env.d.ts | 10P 冻结 / v10P-3 | 65996936fbb042915f7b74a200fcdde7e410f32a669b1ab9597cfaa4b0faddb5 | `IMPLEMENTATION_PLAN.md §2` Vite 客户端环境类型声明 |
| svelte.config.js | 10P 冻结 / v10P-3 | 38f4ed7a7ec5e5c793b4f3809b8f85876ce2ee232392e56c25c2d076e30370a4 | `IMPLEMENTATION_PLAN.md §1.2` Svelte 预处理器配置 |
| tests/contract/actions.contract.test.ts | 10P 冻结 / v10P-3 | 3d7bfc28b710a421196d9aeaac584f7306228d6170f6708786ccd3696764d966 | `IMPLEMENTATION_PLAN.md §5` 消费 `actions-expected.json` 的动作全集双向差集与行为测试 |
| tests/contract/ipc.contract.test.ts | 10P 冻结 / v10P-3 | 9a150c81bec6feddb78d3a6a6c2fa105ad6c37713e298b5cba1ba59818ad6245 | `IMPLEMENTATION_PLAN.md §4.2, §5` 消费共享金样（含 `diffResponse`/`textDiffResponse`/三栏比例）的前后端 IPC 契约测试 |
| tests/fixtures/contracts/actions-expected.json | 10P 冻结 / v10P-3 | 586beb4ce2ef91fc63daa1b9fc7dd5cad41113880246a9ab085db12c7f143c86 | `IMPLEMENTATION_PLAN.md §1.2, §5` 43 项动作独立期望表共享金样 |
| tests/fixtures/contracts/ipc-commands.json | 10P 冻结 / v10P-3 | 15529381fd33782096d3892cbf0e265651f4dae296d490c693d12f31f506ed7e | `IMPLEMENTATION_PLAN.md §1.2, §4.2` 13 条已注册 IPC 命令与参数键（含 `onEvent`）共享清单 |
| tests/fixtures/contracts/ipc-golden.json | 10P 冻结 / v10P-3 | f7b64815e5e454deb6ecaaf167ce765959923b84454b7c9d770c750fe141a889 | `IMPLEMENTATION_PLAN.md §1.2, §4.2` 前后端共用 DTO（含摘要 `diffResponse` 与正文 `textDiffResponse`、三栏比例、脱敏与错误）金样 |
| tests/fixtures/contracts/thresholds.json | 10P 冻结 / v10P-3 | fd65595b88f3ff342f17496b71716c4f7fbef5c4238d88b701e1da6fedc9335a | `PROJECT_SPEC.md §3.2` & `IMPLEMENTATION_PLAN.md §3.1` 阈值、标量口径与分块边界共享样本 |
| tests/ui/10P.smoke.test.ts | 10P 冻结 / v10P-3 | 8d04054bad12d3bfdf2d7029ca3cc6f11dfc01220b03dbde7a5384bf67a1f4cb | `IMPLEMENTATION_PLAN.md §4.1` 10P UI 壳层、900px 弹性防裁切、右键策略与焦点冒烟测试 |
| tests/unit/10P.contract.test.ts | 10P 冻结 / v10P-3 | 3aee96e658d9c184d5ad2f5a22f0bbca1f2b8baefde3ffb4421f841392733187 | `IMPLEMENTATION_PLAN.md §3.1, §4.1` IPC、安全 Channel、`resolveLayoutColumnWidths()`、ping 握手与 RepoStore 竞态测试 |
| tsconfig.json | 10P 冻结 / v10P-3 | 3521f12fedf534260604f2f6747eb95af7bfa7e6e8bd065f8a964a38623dc02f | `IMPLEMENTATION_PLAN.md §1.2` TypeScript 严格模式配置 |
| vite.config.ts | 10P 冻结 / v10P-3 | a3f4ac863f69b010a88d60491b5db07bd610d07145a53fbd3ac35424ed0b227e | `IMPLEMENTATION_PLAN.md §1.2` Vite + Tailwind + Svelte + Vitest 配置 |

> 冻结清单 SHA-256 口径：严格按 IMPLEMENTATION_PLAN.md §1.5.1 对全部 45 个冻结文件按相对路径 UTF-8 字节序排序，逐行以 <sha256>  <path>\n 拼接计算总摘要 = d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d（45/45 单文件哈希均经 Codex R3 独立复算吻合）。

## 波次与任务卡
| 勾选 | 阶段 | 波次 | ID | 状态 | 负责人及写集 | 基线及隔离区 | 回报或失败复现 | 证据 |
|---|---|---|---|---|---|---|---|---|
| [x] | M1.0 | 10P | 10P | DONE_WITH_WAIVER | C / 10P 工程脚手架、IPC 与动作契约、平台适配、测试入口与 docs/PROGRESS.md | 31414ea77ce0ad20281b36d58482e5e7d79bed02 (main) | R1 FAIL -> v10P-2；R2 FAIL -> v10P-3；R3 16/16 门禁 PASS，Codex R3 (rollout-2026-12-21T20-21-53-01a2988d-0f99-7eb0-93f3-c94222f76879.jsonl) 核销 11/20 项、余 3 P0 / 5 P1 / 1 P2 + 3 新项给出 FAIL；达 3 轮封顶规则停止死循环，跳过项已登记并完成小步基线提交 | 16/16 本地门禁 PASS；UTF-8 序总 SHA-256=d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d；R3 报告 /tmp/turret-10p-r3-review.txt |
| [x] | M1.0 | 10A | 10A | DONE_WITH_WAIVER | C / 10A 波次派发与 10A 后双端菜单/窗口/布局串行收口 | dcb87d7 (main) | R1 FAIL (15项) -> R2 FAIL (6 CLOSED/9 OPEN/3 NEW) -> R3 11/11 本地门禁 PASS，Codex R3 (rollout-2026-12-21T23-21-38-01a29931-ab75-7ec3-82a8-1206080f498d.jsonl) 核销 4/12、余 8 OPEN + 4 NEW (3 P0 / 8 P1 / 1 P2) 给出 FAIL；达 3 轮封顶规则登记交灰宝拍板并完成小步提交 | 11/11 本地门禁 PASS；commits cb41456, 0e87ace, e5c8ac8；候选摘要 aefb1812ed73b42ce3ccc013fdfd1914efb37855be52dfd750d51d2158596945；R3 报告 /tmp/turret-10a-r3-review.txt |
| [x] | M1.0 | 10A | 10A.1 | DONE_WITH_WAIVER | R / src-tauri/src/env_fix.rs, src-tauri/src/platform.rs, src-tauri/src/lib.rs, src-tauri/src/ipc.rs | dcb87d7 (main) | R3 封顶：P1-02/P2-03 CLOSED；保留 P0-01、R3-NEW-P0-01、P1-03、NEW-P1-01、NEW-P1-03、R3-NEW-P1-01 交灰宝决策 | commit cb41456；cargo test/clippy 与 check:platform-branches 12/12 PASS |
| [x] | M1.0 | 10A | 10A.2 | DONE_WITH_WAIVER | R / src-tauri/src/git/mod.rs, src-tauri/src/git/state.rs | cb41456 (main) | R3 封顶：R1 P1-04/05/07/P2-02 维持 CLOSED；保留 P0-02、P1-06、P1-08、R3-NEW-P1-02 交灰宝决策 | commit 0e87ace；lib 单测 51/51 PASS |
| [x] | M1.0 | 10A | 10A.3 | DONE_WITH_WAIVER | T / src-tauri/tests/support/fixtures.rs, src-tauri/tests/support/sse.rs, src-tauri/tests/wave_10a.rs, tests/perf/support/seed.ts, tests/unit/10A.3.seed.test.ts | 0e87ace (main) | R3 封顶：P1-09、NEW-P1-02（18 份六格式三版本媒体完整解码）、P2-03 CLOSED；保留 P0-02、P1-10、R3-NEW-P2-01 交灰宝决策 | commit e5c8ac8；wave_10a 8/8 (+1 ignored)、acceptance 11/11、unit 15/15 PASS |
| [x] | M1.0 | 10A | 10A.4 | DONE_WITH_WAIVER | X / 只读 (∅) | e5c8ac8 (main) | Codex (gpt-6.3-astra, ultra, -s read-only) 完成 R1/R2/R3 三轮独立审查，R3 达 3 轮封顶判定 FAIL（3 P0 / 8 P1 / 1 P2 未闭环） | R1 rollout-2026-12-21T21-03-44-01a298b3-5ea7-78f3-943e-16e83c33d657.jsonl；R2 rollout-2026-12-21T22-16-04-01a298f5-91f7-77a3-8256-60439d53d512.jsonl；R3 rollout-2026-12-21T23-21-38-01a29931-ab75-7ec3-82a8-1206080f498d.jsonl |
| [x] | M1.0 | 10B | 10B | DONE_WITH_WAIVER | C / 10B 波次派发与打开到快照串行收口 | d073d20 (main) | R1 FAIL (4 P0 / 26 P1 / 9 P2) -> R2 11/11 本地门禁 PASS；Codex R2 (rollout-2026-12-22T03-30-55-01a29a15-e2ff-7e40-a761-ec7a93ea3609.jsonl) 关闭 P0-01/P0-03/P0-04（3/4 P0 CLOSED），余 1 P0 (P0-02) / 20 P1 / 4 P2 达 2 轮封顶登记并提交推送 | 11/11 本地门禁 PASS；commits be16308, 5c203f0, aab82f6, 9ff5267, 0cab24b；R1 /tmp/turret-10b-r1-review.txt；R2 /tmp/turret-10b-r2-review.txt |
| [x] | M1.0 | 10B | 10B.1 | DONE_WITH_WAIVER | R / src-tauri/src/repo_manager.rs, src-tauri/src/lib.rs, src-tauri/tests/acceptance.rs | d073d20 (main) | R2 闭环 P0-01（独立协调写队列与单调水位）及常规身份漂移/写前重验/异常恢复/锁序/广播桥接；余 P0-02 边界反例（.git 尾随空格归一化）与 R2-NEW-P1-01 | commit aab82f6；lib 108/108、acceptance 11/11、wave_10b 7/7 PASS |
| [x] | M1.0 | 10B | 10B.2 | DONE_WITH_WAIVER | R / src-tauri/src/git/mod.rs, src-tauri/src/git/reader.rs | d073d20 (main) | R2 闭环 P0-04（全路径 diff.autoRefreshIndex=false）、固定 Index OID 快照、gitraw 双前缀无碰撞编码、字面 pathspec、精准 Filter 降级；余 P0-02 固定快照 TOCTOU 反例与 R2-NEW-P1-02/03/04 | commit be16308；lib 108/108、wave_10b 7/7 PASS |
| [x] | M1.0 | 10B | 10B.3 | DONE_WITH_WAIVER | F / src/components/sidebar/Sidebar.svelte, src/stores/focus.svelte.ts, tests/unit/10B.3.test.ts | d073d20 (main) | R2 闭环统一 actionsStore 契约、逐动作流程能力、切仓隔离、Space repeat/in-flight 防护、真实 DOM 焦点与五分区；余部分 P1 细节登记 R2 报告 | commit 9ff5267；test:unit 29/29、test:contract 12/12、test:ui 4/4、check/lint/build PASS |
| [x] | M1.0 | 10B | 10B.4 | DONE_WITH_WAIVER | A / src-tauri/src/ai/keychain.rs, src-tauri/src/ai/mod.rs, src-tauri/src/platform.rs, src-tauri/tests/wave_10b.rs | d073d20 (main) | R2 闭环 P0-03（移除子进程 argv/env 与 PowerShell，改为 macOS Security/CoreFoundation 与 Windows advapi32 进程内原生 FFI）、账号规范化、并发读合并与代际复核；余 R2-NEW-P1-05/06 与 R2-NEW-P2-01 | commits 5c203f0, 0cab24b；check:platform-branches PASS、wave_10b 7/7 PASS |
| [x] | M1.0 | 10C | 10C | DONE_WITH_WAIVER | C / 10C 波次派发与文件往返、首提与监听边界收口 | 909679b (main) | R1 FAIL (2 P0 / 19 P1 / 16 P2) -> R2 11/11 本地门禁 PASS；Codex R2 (rollout-2026-12-22T05-30-30-01a29a83-6072-75f0-bd5c-e7bfe8247e9b.jsonl) 终验 FAIL：R1 37 项 13 CLOSED / 19 PARTIAL / 5 OPEN，残余 1 P0 / 19 P1 / 19 P2 达 2 轮上限登记留待 10I 或后续硬化波次 | 11/11 本地门禁 PASS；R1 /tmp/turret-10c-r1-review.txt；R2 /tmp/turret-10c-r2-review.txt |
| [x] | M1.0 | 10C | 10C.1 | DONE_WITH_WAIVER | R / src-tauri/src/git/cli_writer.rs | 909679b (main) | R2 闭环 P1-02（Unborn 半选精确 --force-remove）、P1-04（仓库身份绑定）、P1-06（NUL 路径文件防命令行超长）、P2-02（Trace2 Hook 失败证据）；余 P1-01/P1-03/P1-05 部分关闭与 R2-NEW-P1-01..06 | wave_10c 5/5、lib 151/151 PASS |
| [x] | M1.0 | 10C | 10C.2 | DONE_WITH_WAIVER | R / src-tauri/src/watcher.rs | 909679b (main) | R2 闭环 P1-09（排除实际 git_dir/common_dir）、P1-10（启动后权威校验）、P2-05/P2-06（注册原子化与停止等待）；余 P1-07（原生 notify 事件源受 Cargo 冻结限制）/P1-08/P1-11/P1-12 部分关闭与 R2-NEW-P1-07 | wave_10c 5/5、lib 151/151 PASS |
| [x] | M1.0 | 10C | 10C.3 | DONE_WITH_WAIVER | F / src/components/working-copy/StatusBanner.svelte, src/components/working-copy/FileList.svelte, tests/unit/10C.3.test.ts | 909679b (main) | R2 闭环 P1-13（跨仓代际与请求令牌隔离）、P2-08（无进行中操作的冲突横幅）；余 P1-14/P1-15 部分关闭与 P2-09/P2-10/P2-11/P2-14 | test:unit 47/47、test:contract 12/12、test:ui 4/4、check/lint/build PASS |
| [x] | M1.0 | 10C | 10C.4 | DONE_WITH_WAIVER | A / src-tauri/src/ai/context.rs | 909679b (main) | R2 闭环 P0-02（Split Index 隔离）、P1-16（浅克隆 Amend 拒绝）、P1-17（replace refs 与工作区属性隔离）；P0-01 部分关闭（传统 Hook 目录已隔离，配置型 Hook 未隔离）；余 P1-18/P1-19 部分关闭与 R2-NEW-P1-08 | lib 151/151、wave_10c 5/5 PASS |
| [x] | M1.0 | 10D | 10D | DONE_WITH_WAIVER | C / 10D 波次派发与 Rust→TS 流事件回放收口 | ed49f77 (main) | R1 FAIL (3 P0 / 23 P1 / 11 P2) -> R2 11/11 本地门禁 PASS；Codex R2 (rollout-2026-12-22T07-24-39-01a29aeb-e133-7f53-b3f7-6cdb33aeba8f.jsonl) 终验 FAIL：R1 37 项 17 CLOSED / 19 PARTIAL / 1 OPEN，残余 3 P0 / 21 P1 / 13 P2 达 2 轮上限登记留待 10I 或后续硬化波次 | 11/11 本地门禁 PASS；R1 /tmp/turret-10d-r1-review.txt；R2 /tmp/turret-10d-r2-review.txt |
| [x] | M1.0 | 10D | 10D.1 | DONE_WITH_WAIVER | R / src-tauri/src/git/reader.rs | ed49f77 (main) | R2 闭环 P1-04（未跟踪读取快照范围）、P1-06（单片仅返回目标 Hunk 目录）、P1-07（UTF-8 安全续片 128 KiB）、P1-10（未跟踪结构化 Diff 防文件名注入）、P2-01/P2-02；余 P1-05/P1-08/P1-09 部分关闭与 R2-NEW-P1-01/02/03 | wave_10d 9/9、lib 186/186 PASS |
| [x] | M1.0 | 10D | 10D.2 | DONE_WITH_WAIVER | F / src/components/working-copy/Composer.svelte, src/stores/draft.svelte.ts, tests/unit/10D.2.test.ts | ed49f77 (main) | R2 闭环 P1-11（跨仓草稿隔离）、P1-12（切仓后旧结果拦截）、P1-22（Rust→TS 同源回放）；lib.rs 接入真实 repo_commit 与 Hook 实时输出；余 P1-13/P1-14 部分关闭、P2-03/P2-11 部分关闭与 R2-NEW-P0-01、R2-NEW-P1-04/05/06/08 | test:unit 76/76（10D.2 20 项）、test:contract 12/12、test:ui 4/4 PASS |
| [x] | M1.0 | 10D | 10D.3 | DONE_WITH_WAIVER | A / src-tauri/src/ai/client.rs | ed49f77 (main) | R2 闭环 P0-02（成功 SSE 密钥跨块拦截）、P1-02（远程明文 HTTP 限制）、P1-03（请求正文零落盘）、P1-19（原子终态裁决）、P1-20（有界缓冲与队列）、P2-09；P0-03 部分关闭（-q/-g/协议限制/环境清理已落实，仍按宿主 PATH 查找 curl）；余 P1-15/16/17/18/21 部分关闭与 R2-NEW-P1-09 | wave_10d 9/9、lib 186/186 PASS |
| [x] | M1.0 | 10D | 10D.4 | DONE_WITH_WAIVER | F / src/components/settings/GeneralSettings.svelte, src/components/settings/AiSettings.svelte, tests/unit/10D.4.test.ts | ed49f77 (main) | R2 闭环 P2-06（凭据状态查询竞态）、P2-07（凭据异常脱敏）；P0-01 部分关闭（Query/Fragment/用户凭据已拒绝，路径参数与编码形式仍可落盘）；P1-01 部分关闭（默认凭据适配器不再伪成功，生产凭据操作未接入）；余 P2-05/P2-08 部分关闭与 R2-NEW-P1-07、R2-NEW-P2-02/07 | test:unit 76/76（10D.4 9 项）、check/lint/build PASS |
| [x] | M1.0 | 10E | 10E | DONE_WITH_WAIVER | C / 10E 波次派发与菜单路由、预览句柄及文本高亮收口 | 9169283 (main) | R1 FAIL (7 P0 / 20 P1 / 6 P2) -> R2 11/11 本地门禁 PASS；Codex R2 (rollout-2026-12-22T09-30-32-01a29b5f-2035-72d3-82a6-fafca5bfc5ad.jsonl) 终验 FAIL：R1 33 项 13 CLOSED / 20 PARTIAL / 0 OPEN + R2 新增 7 P1 / 4 P2，残余 4 P0 / 21 P1 / 6 P2 达 2 轮上限登记留待 10I 或后续硬化波次 | 11/11 本地门禁 PASS；R1 /tmp/turret-10e-r1-review.txt；R2 /tmp/turret-10e-r2-review.txt |
| [x] | M1.0 | 10E | 10E.1 | DONE_WITH_WAIVER | F / src/components/diff-viewer/DiffViewer.svelte, src/components/diff-viewer/UnifiedDiff.svelte, src/components/diff-viewer/shiki.worker.ts, vite.config.ts, tests/unit/10E.1.test.ts | 9169283 (main) | R2 闭环 P0-01（客户端真实挂载防无限循环与 pending 去重）、P0-02（ES Module Worker 分片构建）、P2-03（摘要 Hunk 标题）、P2-04（Worker 失败降级）；余 P1-12/P1-13 部分关闭与 R2-NEW-P1-06 | test:unit 156/156（10E.1 23 项）、pnpm build/check/lint PASS |
| [x] | M1.0 | 10E | 10E.2 | DONE_WITH_WAIVER | F / src/components/working-copy/AiControls.svelte, src/components/working-copy/Composer.svelte, src/stores/draft.svelte.ts, tests/unit/10E.2.test.ts | 9169283 (main) | R2 闭环 P0-07（手改任一字段保留完整草稿与取消竞态保护）、P1-14（流帧顺序校验）、P2-05；P0-05/P1-15/P1-16/P1-17 部分关闭，新增 R2-NEW-P1-02/04/07 | test:unit 156/156（10E.2 40 项）、test:contract 12/12、test:ui 4/4 PASS |
| [x] | M1.0 | 10E | 10E.3 | DONE_WITH_WAIVER | F / src/components/toolbar/Toolbar.svelte, src/components/toolbar/Activity.svelte, src/App.svelte, src/stores/actions.svelte.ts, tests/unit/10E.3.test.ts | 9169283 (main) | R2 闭环 P2-01（显式 stream 字段优先）、P2-02（菜单监听失败回滚）；P0-03（生产原生菜单链路未完全贯通）/P0-06（AI Activity 取消终态）/P1-18/P1-19/P1-20 部分关闭，新增 R2-NEW-P1-05 | test:unit 156/156（10E.3 17 项）、pnpm check/lint/build PASS |
| [x] | M1.0 | 10E | 10E.4 | DONE_WITH_WAIVER | R / src-tauri/src/git/reader.rs, src-tauri/src/lib.rs, src-tauri/src/ipc.rs, src-tauri/tests/wave_10e_integration.rs | 9169283 (main) | R2 闭环 P1-03/P1-08/P1-09/P1-10/P1-11（6 类图片魔数与三基准读取、纯 Mode/Rename 判定、纯读零改 Index）；P0-04（正式凭据配置与运行时确认）/P1-01/02/04/05/06/07 部分关闭，新增 R2-NEW-P1-01（预览缓存内存计费）/03（写操作提前取消表绑定仓库） | cargo test 252 passed/1 ignored（wave_10e_integration 21/21）、platform-branches 18/18 PASS |
| [x] | M1.0 | 10F | 10F | DONE_WITH_WAIVER | C / 10F 波次派发与布局、分隔、媒体槽接线及清桩收口 | 9523bd7 (main) | R1 (rollout-2026-12-22T10-43-21-01a29ba1-ccdc-7162-8ea0-1a32bac24819.jsonl) FAIL (10 P0 / 10 P1 / 3 P2) -> R2 11/11 本地门禁 PASS；Codex R2 (rollout-2026-12-22T12-01-44-01a29be9-8e69-7762-8f8a-b333e9673f43.jsonl, gpt-6.3-astra ultra read-only) 终验 FAIL：R1 23 项 11 FIXED / 12 PARTIAL + R2 新增 1 P0 / 4 P1 / 4 P2，残余 8 P0 / 7 P1 / 6 P2 达 2 轮上限登记留待 10I 集中收敛；冻结文件/平台白名单/13 IPC 结构全 PASS | 11/11 本地门禁 PASS（Rust 281 passed/1 ignored，前端 237 passed，platform-branches 18/18 含故障注入）；R1 /tmp/turret-10f-codex-r1-result.md；R2 /tmp/turret-10f-codex-r2-result.md |
| [x] | M1.0 | 10F | 10F.1 | DONE_WITH_WAIVER | F + R / src-tauri/src/lib.rs, src-tauri/src/platform.rs, src-tauri/src/ipc.rs, src-tauri/tauri.conf.json, src-tauri/capabilities/default.json, src/lib/ipc.ts, src/lib/actions.ts, src/stores/layout.svelte.ts, src/stores/actions.svelte.ts, src/components/working-copy/WorkingCopySplit.svelte, src/App.svelte, src/app.css, tests/unit/10F.1.test.ts | 9523bd7 (main) | R2 闭环 P0-05/P0-06（可信 AppHandle 原子存储与平台原子替换）、P1-01/P1-02/P1-04/P1-05/P1-06、P2-01；残余 P0-02（DPI重复缩放）、P0-03（旧窗口绕过写入序号）、P0-04（切仓等待显示器查询串写）、P0-07（原生菜单窗口/焦点/状态同步）、P0-N01（原生菜单撤销重命名遗留暂存删除）、P1-N01/N02/N03、P2-N01 移交 10I | test:unit 199/199、test:contract 12/12、pnpm check/lint/build PASS |
| [x] | M1.0 | 10F | 10F.2 | DONE_WITH_WAIVER | F + R / src-tauri/src/git/reader.rs, src/components/diff-viewer/ImageDiff.svelte, src/components/diff-viewer/MetadataDiff.svelte, src/components/diff-viewer/DiffViewer.svelte, tests/unit/10F.2.test.ts | 9523bd7 (main) | R2 闭环 P0-01（受限 turret-preview 协议与 CSP 接线）、P1-03（预览句柄所有权与迟到释放）、P1-07（同 blob 复合纯元数据 RenameOnly + 双侧路径/权限）；残余 P1-08（前后端 SVG 命名空间策略一致化与 WebView 运行时监测）、P2-02/P2-N02/P2-N03 移交 10I | test:unit 199/199（10F.2 19 项）、wave_10e_integration 21/21 PASS |
| [x] | M1.0 | 10F | 10F.3 | DONE_WITH_WAIVER | T / src-tauri/tests/acceptance.rs, src-tauri/tests/cases/a.rs, src-tauri/tests/cases_a.rs, src-tauri/tests/support/fixtures.rs, tests/ui/a.test.ts, tests/perf/a.ts | 9523bd7 (main) | 已纳入 16 个 a 系列用例、3 个故障注入及 Q0/Q10 校验、P10 拒绝零采样假绿；残余 P0-08（UI 入口按前缀过滤）、P0-09（a14 生产回调真实接线）、P0-10（a15 真实图片解码与 WebView 渲染）、P1-09/P1-10/P1-N04、P2-03/P2-N04 移交 10I | cargo test 281 passed（acceptance 32/32）、test:ui 26/26（a.test.ts 22/22）PASS |
| [x] | M1.0 | 10I | 10I | DONE_WITH_WAIVER | C + V / M1.0 端到端集成验收与 G-M1.0 前序收口 | ea5deb4 (main) | R1 (rollout-2026-12-22T13-33-45-01a29c3d-ce1f-79d1-9705-87899bc833ec.jsonl, gpt-6.3-astra ultra read-only) FAIL (13 P0 / 10 P1 / 1 P2) -> agy /swarm R2 定向修复 -> R2 后 11/11 本地门禁 PASS；Codex R2 (rollout-2026-12-22T14-52-31-01a29c85-e807-7131-b95f-73b676bb3249.jsonl, gpt-6.3-astra ultra read-only) 终验 FAIL：R1 24 项 13 FIXED / 8 PARTIAL / 3 OPEN + R2 新增 1 P0 / 5 P1 / 2 P2，残余 7 P0（P0-02 POSIX孤儿进程组 PARTIAL、P0-04 Base URL多层编码 PARTIAL、P0-06 连字符认证头脱敏 PARTIAL、P0-07 配置版本与生成绑定 PARTIAL、P0-10 旧布局继承新版本 PARTIAL、P0-13 a15六格式真解码假绿 PARTIAL、R2-NEW-P0-01 配置恢复失败可能把私有密钥发往默认端点）、10 P1（P1-03 PARTIAL、P1-04/P1-05/P1-09 OPEN、P1-10 PARTIAL、R2-NEW-P1-01..05）、2 P2（R2-NEW-P2-01/02），达 2 轮上限登记；硬红线（冻结文件/Tokio 无 macros/平台白名单 6 块/13 IPC/12 错误码）全 PASS；Codex 另指出 11/11 门禁尚未证明真实 Tauri 桌面构建启动与双向 IPC 往返 | 11/11 本地门禁 PASS（cargo fmt --check / check --all-targets / clippy -D warnings / test --offline --locked：Rust 321 passed/0 failed/1 ignored（lib 228、acceptance 38、wave_10a 12+1 ignored、wave_10b 7、wave_10c 5、wave_10d 9、wave_10e_integration 22）；前端 250/250：unit 209 + contract 12 + ui 29；pnpm check/lint 0 errors、build PASS；platform-branches 含故障注入 PASS）；R1 /tmp/turret-10i-codex-r1-result.md；R2 /tmp/turret-10i-codex-r2-result.md |
| [x] | M1.1 | 11P | 11P | CAPPED_R2_COMMITTED | C / M1.1 串行前置：冻结书签、聚焦、Clone 进度、单仓身份、历史、Amend 与同步契约 | 3b805c5 (main) | R1 (rollout-2026-12-22T17-40-07-01a29d1f-58eb-7103-bf09-1ac9550d68dd.jsonl, gpt-6.3-astra ultra read-only) FAIL (0 P0 / 9 P1 / 10 P2) -> agy /swarm R2 修复 -> R2 11/11 本地门禁 PASS（cargo fmt --check / check --all-targets / clippy -D warnings / test --offline --locked：Rust 358 passed / 0 failed / 1 ignored（lib 251、acceptance 39、wave_10a 12+1 ignored、wave_10b 8、wave_10c 5、wave_10d 9、wave_10e_integration 26、wave_11p 8）；前端 276 passed：unit 225 + contract 21 + ui 30；pnpm check/lint 0 errors、build PASS；platform-branches 含故障注入 PASS）；Codex R2 (rollout-2026-12-22T18-34-56-01a29d51-8ae2-7a03-9812-506e46f9e04b.jsonl, gpt-6.3-astra ultra read-only) FAIL：R1 19 项 10 FIXED / 9 PARTIAL，残余 0 P0 / 6 P1（P1-01 流式通道绑定错误时合法帧全量丢失 PARTIAL、P1-02 无效通道仍能通过 PARTIAL、P1-03 慢克隆夹具外来文件识别与无覆盖交付缺口 PARTIAL、P1-04 真实限速已接通但取消证明不足 PARTIAL、P1-09 整数边界尚未全面统一 PARTIAL、R2-P1-01 进程树退出未确认时仍删除暂存目录） / 12 P2（P2-02/P2-04/P2-05/P2-06 PARTIAL、R2-P2-01 残缺终帧可提前锁死新 Channel、R2-P2-02 新增 Commit Diff 校验导致既有 M1.0 含制表符等合法文件名被拒、R2-P2-03 根提交 Parent JSON 序列化不一致、R2-P2-04 Commit Detail 与 Parent Diff 金样统计矛盾、R2-P2-05 Commit OID 校验允许可变引用、R2-P2-06 流式帧守卫双端语义差异、R2-P2-07 Clone 进度探针依赖宿主语言环境、P2-EX-01 局部配置读取失败可能被判为未设置） | /tmp/turret-11p-codex-r2-result.md |
| [ ] | M1.1 | 11A | 11A | PENDING | C / 11A 波次派发与注册、聚焦、关闭释放及 Open Quickly 串行收口 | NONE | NONE | NONE |
| [ ] | M1.1 | 11A | 11A.1 | PENDING | R / src-tauri/src/repo_manager.rs | NONE | NONE | NONE |
| [ ] | M1.1 | 11A | 11A.2 | PENDING | R / src-tauri/src/git/reader.rs | NONE | NONE | NONE |
| [ ] | M1.1 | 11A | 11A.3 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.1 | 11A | 11A.4 | PENDING | X / 只读 (∅) | NONE | NONE | NONE |
| [ ] | M1.1 | 11B | 11B | PENDING | C / 11B 波次派发与切仓、历史、Amend 及同步串行收口 | NONE | NONE | NONE |
| [ ] | M1.1 | 11B | 11B.1 | PENDING | F / src/components/bookmarks/Bookmarks.svelte, src/components/bookmarks/OpenQuickly.svelte, tests/unit/11B.1.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11B | 11B.2 | PENDING | F / src/components/commit-list/CommitList.svelte, src/components/commit-list/CommitDetails.svelte, tests/unit/11B.2.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11B | 11B.3 | PENDING | F / src/components/working-copy/Composer.svelte, src/stores/draft.svelte.ts, tests/unit/11B.3.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11B | 11B.4 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.1 | 11C | 11C | PENDING | C / 11C 波次派发与菜单/工具栏统一及并发多窗不串流校验 | NONE | NONE | NONE |
| [ ] | M1.1 | 11C | 11C.1 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.1 | 11C | 11C.2 | PENDING | F / src/components/sidebar/Branches.svelte, src/components/sidebar/RefTree.svelte, tests/unit/11C.2.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11C | 11C.3 | PENDING | F / src/components/toolbar/Sync.svelte, src/components/toolbar/Branch.svelte, src/components/toolbar/Push.svelte, tests/unit/11C.3.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11C | 11C.4 | PENDING | T / src-tauri/tests/cases/b.rs, tests/ui/b.test.ts, tests/perf/b.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11D | 11D | PENDING | C / 11D 波次派发与 Clone 及单仓身份接线与三目录隔离核验 | NONE | NONE | NONE |
| [ ] | M1.1 | 11D | 11D.1 | PENDING | F / src/components/bookmarks/CloneDialog.svelte, src/components/bookmarks/CloneProgress.svelte, tests/unit/11D.1.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11D | 11D.2 | PENDING | F / src/components/settings/RepoIdentity.svelte, tests/unit/11D.2.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11D | 11D.3 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.1 | 11D | 11D.4 | PENDING | T / src-tauri/tests/cases/b.rs, tests/ui/b.test.ts | NONE | NONE | NONE |
| [ ] | M1.1 | 11I | 11I | PENDING | C + V / M1.1 端到端集成验收与 G-M1.1 前序收口 | NONE | NONE | NONE |
| [ ] | M1.2 | 12P | 12P | PENDING | C / M1.2 串行前置：冻结原始 Patch、Hunk 动作、废纸篓、Ignore、Stash、历史动作、lease、RemoteSpec 与 TagSpec | NONE | NONE | NONE |
| [ ] | M1.2 | 12A | 12A | PENDING | C / 12A 波次派发与原始来源金样交付 | NONE | NONE | NONE |
| [ ] | M1.2 | 12A | 12A.1 | PENDING | R / src-tauri/src/git/reader.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12A | 12A.2 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12A | 12A.3 | PENDING | F / src/components/diff-viewer/SplitDiff.svelte, src/components/diff-viewer/alignedRows.ts, tests/unit/12A.3.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12A | 12A.4 | PENDING | X / 只读 (∅) | NONE | NONE | NONE |
| [ ] | M1.2 | 12B | 12B | PENDING | C / 12B 波次派发与真实 Patch 往返、外部保存拒绝与 Stash 冲突收口 | NONE | NONE | NONE |
| [ ] | M1.2 | 12B | 12B.1 | PENDING | R / src-tauri/src/git/patcher.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12B | 12B.2 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12B | 12B.3 | PENDING | F / src/components/working-copy/FileMenu.svelte, src/components/diff-viewer/HunkActions.svelte, tests/unit/12B.3.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12B | 12B.4 | PENDING | F / src/components/stash-view/StashList.svelte, src/components/stash-view/StashDetails.svelte, src/components/toolbar/Stash.svelte, tests/unit/12B.4.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12C | 12C | PENDING | C / 12C 波次派发与历史动作及显式 lease argv 核查 | NONE | NONE | NONE |
| [ ] | M1.2 | 12C | 12C.1 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12C | 12C.2 | PENDING | F / src/components/commit-list/HistoryMenu.svelte, src/components/commit-list/ResetDialog.svelte, tests/unit/12C.2.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12C | 12C.3 | PENDING | F / src/components/toolbar/Push.svelte, tests/unit/12C.3.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12C | 12C.4 | PENDING | T / src-tauri/tests/cases/c.rs, tests/ui/c.test.ts, tests/perf/c.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12D | 12D | PENDING | C / 12D 波次派发与远端管理、引用树及书签刷新收口 | NONE | NONE | NONE |
| [ ] | M1.2 | 12D | 12D.1 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12D | 12D.2 | PENDING | R / src-tauri/src/git/reader.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12D | 12D.3 | PENDING | F / src/components/sidebar/Remotes.svelte, src/components/sidebar/RemoteDialog.svelte, tests/unit/12D.3.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12E | 12E | PENDING | C / 12E 波次派发与双入口标签、原生菜单接线及待接线清零 | NONE | NONE | NONE |
| [ ] | M1.2 | 12E | 12E.1 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | M1.2 | 12E | 12E.2 | PENDING | F / src/components/sidebar/Tags.svelte, src/components/sidebar/TagDialog.svelte, tests/unit/12E.2.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12E | 12E.3 | PENDING | T / src-tauri/tests/cases/c.rs, tests/ui/c.test.ts | NONE | NONE | NONE |
| [ ] | M1.2 | 12I | 12I | PENDING | C + V / M1.2 端到端集成验收与 G-M1.2 前序收口 | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20P | 20P | PENDING | C / M2 串行前置：冻结行选区、泳道游标、过滤键、拖放意图表、撤销预览与后台调度 | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20A | 20A | PENDING | C / 20A 波次派发与行级、撤销及跨页样例签发 | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20A | 20A.1 | PENDING | R / src-tauri/src/git/patcher.rs | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20A | 20A.2 | PENDING | R / src-tauri/src/undo_stack.rs | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20A | 20A.3 | PENDING | R / src-tauri/src/git/reader.rs | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20A | 20A.4 | PENDING | X / 只读 (∅) | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20B | 20B | PENDING | C / 20B 波次派发与字节回归、撤销保护及图筛选挂载 | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20B | 20B.1 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20B | 20B.2 | PENDING | F / src/components/diff-viewer/LineSelection.svelte, src/components/diff-viewer/LineActions.svelte, tests/unit/20B.2.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20B | 20B.3 | PENDING | F / src/components/commit-list/CommitGraph.svelte, src/components/commit-list/FilterBar.svelte, src/components/commit-list/FileHistory.svelte, src/components/commit-list/Blame.svelte, tests/unit/20B.3.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20B | 20B.4 | PENDING | F / src/stores/drag.svelte.ts, src/components/quick-actions/DragLayer.svelte, tests/unit/20B.4.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20C | 20C | PENDING | C / 20C 波次派发与调度、前台操作与 lease 隔离收口 | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20C | 20C.1 | PENDING | R / src-tauri/src/repo_manager.rs | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20C | 20C.2 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20C | 20C.3 | PENDING | F / src/stores/undo.svelte.ts, src/components/working-copy/UndoPreview.svelte, tests/unit/20C.3.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20C | 20C.4 | PENDING | F / src/components/sidebar/BranchDrop.svelte, src/components/sidebar/RemoteDrop.svelte, src/components/stash-view/StashDrop.svelte, tests/unit/20C.4.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20D | 20D | PENDING | C / 20D 波次派发与拖放槽、全局撤销、设置与全源/目标回放收口 | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20D | 20D.1 | PENDING | F / src/components/settings/FetchSettings.svelte, src/components/toolbar/FetchStatus.svelte, src/components/toolbar/AutoStash.svelte, tests/unit/20D.1.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20D | 20D.2 | PENDING | F / src/components/working-copy/FileList.svelte, src/components/working-copy/FileMenu.svelte, src/components/commit-list/CommitList.svelte, tests/unit/20D.2.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20D | 20D.3 | PENDING | T / src-tauri/tests/cases/d.rs, tests/ui/d.test.ts, tests/perf/d.ts | NONE | NONE | NONE |
| [ ] | Milestone 2 | 20I | 20I | PENDING | C + V / Milestone 2 端到端集成验收与 G-M2 前序收口 | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30P | 30P | PENDING | C / M3 串行前置：冻结变基、冲突来源、子模块、动作目录、深浅 Token 与 .github/workflows/desktop.yml | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30A | 30A | PENDING | C / 30A 波次派发与来源、动作可用性、系统主题及全局 Token 接线 | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30A | 30A.1 | PENDING | R / src-tauri/src/git/state.rs | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30A | 30A.2 | PENDING | R / src-tauri/src/git/reader.rs | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30A | 30A.3 | PENDING | F / src/components/quick-actions/QuickActions.svelte, src/components/quick-actions/ActionResults.svelte, tests/unit/30A.3.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30A | 30A.4 | PENDING | X / 只读 (∅) | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30B | 30B | PENDING | C / 30B 波次派发与临时仓重写核实及本机预构建包生成 | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30B | 30B.1 | PENDING | R / src-tauri/src/git/cli_writer.rs | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30B | 30B.2 | PENDING | F / src/components/commit-list/RebaseEditor.svelte, src/components/commit-list/RebaseStep.svelte, tests/unit/30B.2.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30B | 30B.3 | PENDING | F / src/components/conflict-wizard/ConflictWizard.svelte, src/components/conflict-wizard/ConflictBlock.svelte, src/components/conflict-wizard/MergeTool.svelte, tests/unit/30B.3.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30B | 30B.4 | PENDING | F / src/components/sidebar/Submodules.svelte, src/components/sidebar/SubmoduleDialog.svelte, src/components/bookmarks/FolderDrag.svelte, tests/unit/30B.4.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30C | 30C | PENDING | C / 30C 波次派发、权限回收、主题与流水线修订及受影响产物重建 | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30C | 30C.1 | PENDING | T / src-tauri/tests/cases/e.rs, tests/ui/e.test.ts, tests/perf/e.ts, tests/ui/install.test.ts | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30C | 30C.2 | PENDING | V / 只读 (∅) | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30C | 30C.3 | PENDING | X / 只读 (∅) | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30C | 30C.4 | PENDING | V / 只读 (∅) | NONE | NONE | NONE |
| [ ] | Milestone 3 | 30I | 30I | PENDING | C + V / 最终本机安装包重建、干净安装/升级/卸载验收与 G-M3 收口 | NONE | NONE | NONE |

## 门禁与本机证据
| 波次或 G-M* | 门 / 用例 / 变体 | 候选摘要 | 宿主与刷新率 | A 轨结论 | B 轨本地契约 | 实测通过数/总数与证据 | V 意见 |
|---|---|---|---|---|---|---|---|
| 10P | Wave Integration Gate (10P) | v10P-3 (d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d) | macOS 27.3 (26C62) arm64 @ 60.00Hz | PASS (本地 16/16) | PASS (6/6 dual-adapter + A1-A4/B1-B2) | 本地全量 16/16 门禁 PASS（前端 check/lint/build、unit 9/9、contract 12/12、ui 4/4、platform-branches、perf 10P exit 0 / P10 exit 1、cargo fmt/check/clippy/test 26/26、tauri build --no-bundle、TURRET_IPC_SMOKE=1） | FAIL_CAPPED_R3（Codex R3 核销 11/20；保留 P0-02 注释/参数静态对抗、P0-03 真实 WebView 反向 invoke、P0-04 金样版本标签、P1-02/03/05/07/NEW-P1-05、R3-NEW-P1-01/02、P2-02、R3-NEW-P2-01 转后续波次或灰宝决策） |
| 10A | Exit Gate (10A.1) | v10A-R3 (cb41456) | macOS 27.3 (26C62) arm64 @ 60.00Hz | PASS | PASS (12/12 dual-adapter + A1-A4/B1-B2) | cargo fmt/check/clippy -D warnings PASS；EnvFixState 启动接线与 platform 进程树监管单测 PASS | FAIL_CAPPED_R3（保留 P0-01、R3-NEW-P0-01、P1-03、NEW-P1-01、NEW-P1-03、R3-NEW-P1-01） |
| 10A | Exit Gate (10A.2) | v10A-R3 (0e87ace) | macOS 27.3 (26C62) arm64 @ 60.00Hz | PASS | PASS | cargo test --lib 51/51 PASS（含七态状态机、sequencer/am、packed-refs/reftable、原始字节 BOM 路径与漂移检测） | FAIL_CAPPED_R3（保留 P0-02、P1-06、P1-08、R3-NEW-P1-02） |
| 10A | Exit Gate (10A.3) | v10A-R3 (e5c8ac8) | macOS 27.3 (26C62) arm64 @ 60.00Hz | PASS | PASS | wave_10a 8/8 (+1 ignored)、acceptance 11/11、unit 15/15（含 10A.3.seed 6/6）、contract 12/12、ui 4/4、18 份媒体样本完整解码 | FAIL_CAPPED_R3（保留 P0-02 夹具 git 参数仓界、P1-10 Windows 取消断言与 ICO 三尺寸、R3-NEW-P2-01） |
| 10A | Exit Gate (10A.4) | v10A-R3 (aefb1812ed73b42ce3ccc013fdfd1914efb37855be52dfd750d51d2158596945) | macOS 27.3 (26C62) arm64 @ 60.00Hz | PASS (只读独立复验完成) | PASS (工作区范围与 10P 冻结契约零越界) | Codex R3 (gpt-6.3-astra ultra) 独立核验 R1 6 项无回归、R2 12 项核销 4 项、复算 10P 冻结摘要一致 | FAIL_CAPPED_R3（12 项未闭环/新发现：3 P0 / 8 P1 / 1 P2） |
| 10A | Wave Integration Gate (10A) | v10A-R3 (aefb1812ed73b42ce3ccc013fdfd1914efb37855be52dfd750d51d2158596945) | macOS 27.3 (26C62) arm64 @ 60.00Hz | PASS (本地 11/11) | PASS (12/12 dual-adapter + A1-A4/B1-B2) | 全部 11 项本地门禁 PASS：cargo fmt/check/clippy -D warnings、cargo test 70 passed/0 failed/1 ignored (lib 51 + acceptance 11 + wave_10a 8)、check:platform-branches 12/12 + 故障注入、pnpm check/lint (13 files, 0 violations)/build (120 modules, 462ms)、unit 15/15、contract 12/12、ui 4/4 | FAIL_CAPPED_R3（Codex R3 核销 R2 4/12，余 8 OPEN: P0-01/P0-02/P1-03/P1-06/P1-08/P1-10/NEW-P1-01/NEW-P1-03 + 4 NEW: R3-NEW-P0-01/R3-NEW-P1-01/R3-NEW-P1-02/R3-NEW-P2-01，按 3 轮封顶交灰宝拍板） |
| 10B | Exit Gate (10B.1) | cargo fmt/check/clippy/test + wave_10b | PASS (lib 108/108, acceptance 11/11, wave_10b 7/7) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10b-r2-review.txt | commit aab82f6 |
| 10B | Exit Gate (10B.2) | cargo fmt/check/clippy/test + wave_10b | PASS (lib 108/108, wave_10b 7/7) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10b-r2-review.txt | commit be16308 |
| 10B | Exit Gate (10B.3) | pnpm check/lint/build/test:unit/test:contract/test:ui | PASS (unit 29/29, contract 12/12, ui 4/4) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10b-r2-review.txt | commit 9ff5267 |
| 10B | Exit Gate (10B.4) | cargo test + pnpm check:platform-branches (含故障注入) | PASS (platform-branches PASS, wave_10b 7/7) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10b-r2-review.txt | commits 5c203f0, 0cab24b |
| 10B | Wave Integration Gate (10B) | 全部 11 项本地门禁 + Codex R1/R2 (gpt-6.3-astra ultra) | 11/11 LOCAL PASS；Codex R2: 3/4 P0 CLOSED，余 1 P0 / 20 P1 / 4 P2 | CAPPED_R2_COMMITTED | FAIL_CAPPED_R2 | R1: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T02-43-32-01a299ea-813c-74b1-8be6-c4c3b129e903.jsonl; R2: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T03-30-55-01a29a15-e2ff-7e40-a761-ec7a93ea3609.jsonl | commits be16308, 5c203f0, aab82f6, 9ff5267, 0cab24b |
| 10C | Exit Gate (10C.1) | cargo fmt/check/clippy/test + wave_10c | PASS (lib 151/151, acceptance 11/11, wave_10c 5/5) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10c-r2-review.txt | 10C 小步提交 |
| 10C | Exit Gate (10C.2) | cargo fmt/check/clippy/test + wave_10c | PASS (lib 151/151, wave_10c 5/5) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10c-r2-review.txt | 10C 小步提交 |
| 10C | Exit Gate (10C.3) | pnpm check/lint/build/test:unit/test:contract/test:ui | PASS (unit 47/47, contract 12/12, ui 4/4) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10c-r2-review.txt | 10C 小步提交 |
| 10C | Exit Gate (10C.4) | cargo test + pnpm check:platform-branches (含故障注入) | PASS (platform-branches 18/18, wave_10c 5/5) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10c-r2-review.txt | 10C 小步提交 |
| 10C | Wave Integration Gate (10C) | 全部 11 项本地门禁 + Codex R1/R2 (gpt-6.3-astra ultra) | 11/11 LOCAL PASS；Codex R2 FAIL: R1 13/37 CLOSED，残余 1 P0 / 19 P1 / 19 P2 | CAPPED_R2_COMMITTED | FAIL_CAPPED_R2 | R1: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T04-37-37-01a29a52-f44f-7c40-bab0-044ea31bcaad.jsonl; R2: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T05-30-30-01a29a83-6072-75f0-bd5c-e7bfe8247e9b.jsonl | 10C 小步提交 |
| 10D | Exit Gate (10D.1) | cargo fmt/check/clippy/test + wave_10d | PASS (lib 186/186, acceptance 11/11, wave_10d 9/9) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10d-r2-review.txt | 10D 小步提交 |
| 10D | Exit Gate (10D.2) | pnpm check/lint/build/test:unit/test:contract/test:ui + cargo test | PASS (unit 76/76, contract 12/12, ui 4/4) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10d-r2-review.txt | 10D 小步提交 |
| 10D | Exit Gate (10D.3) | cargo fmt/check/clippy/test + wave_10d | PASS (lib 186/186, wave_10d 9/9) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10d-r2-review.txt | 10D 小步提交 |
| 10D | Exit Gate (10D.4) | pnpm check/lint/build/test:unit + pnpm check:platform-branches (含故障注入) | PASS (platform-branches 18/18, unit 76/76) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10d-r2-review.txt | 10D 小步提交 |
| 10D | Wave Integration Gate (10D) | 全部 11 项本地门禁 + Codex R1/R2 (gpt-6.3-astra ultra) | 11/11 LOCAL PASS；Codex R2 FAIL: R1 17/37 CLOSED，残余 3 P0 / 21 P1 / 13 P2 | CAPPED_R2_COMMITTED | FAIL_CAPPED_R2 | R1: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T06-17-34-01a29aae-74ea-7760-a3c6-9ae7e6b39024.jsonl; R2: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T07-24-39-01a29aeb-e133-7f53-b3f7-6cdb33aeba8f.jsonl | 10D 小步提交 |
| 10E | Exit Gate (10E.1) | pnpm check/lint/build/test:unit | PASS (unit 156/156, 10E.1 23/23, ES Worker build PASS) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10e-r2-review.txt | 10E 小步提交 |
| 10E | Exit Gate (10E.2) | pnpm check/lint/build/test:unit/test:contract/test:ui | PASS (unit 156/156, 10E.2 40/40, contract 12/12, ui 4/4) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10e-r2-review.txt | 10E 小步提交 |
| 10E | Exit Gate (10E.3) | pnpm check/lint/build/test:unit + pnpm check:platform-branches (含故障注入) | PASS (platform-branches 18/18, unit 156/156, 10E.3 17/17) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10e-r2-review.txt | 10E 小步提交 |
| 10E | Exit Gate (10E.4) | cargo fmt/check/clippy/test + wave_10e_integration | PASS (lib 187/187, acceptance 11/11, wave_10e_integration 21/21, total 252 passed/1 ignored) | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | /tmp/turret-10e-r2-review.txt | 10E 小步提交 |
| 10E | Wave Integration Gate (10E) | 全部 11 项本地门禁 + Codex R1/R2 (gpt-6.3-astra ultra) | 11/11 LOCAL PASS；Codex R2 FAIL: R1 13/33 CLOSED，残余 4 P0 / 21 P1 / 6 P2 | CAPPED_R2_COMMITTED | FAIL_CAPPED_R2 | R1: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T08-24-37-01a29b22-c5e9-71d2-b71f-7795ba1cacdc.jsonl; R2: /Users/kurisu/.codex/sessions/2026/12/22/rollout-2026-12-22T09-30-32-01a29b5f-2035-72d3-82a6-fafca5bfc5ad.jsonl | 10E 小步提交 |
| 10F | Exit Gate (10F.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 10F | Exit Gate (10F.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 10F | Exit Gate (10F.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 10F | Wave Integration Gate (10F) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 10I | Wave Integration Gate (10I) | ea5deb4 | v10I-R2 | CAPPED_R2_DONE（11/11 本地门禁 PASS（cargo fmt --check / check --all-targets / clippy -D warnings / test --offline --locked：Rust 321 passed/0 failed/1 ignored（lib 228、acceptance 38、wave_10a 12+1 ignored、wave_10b 7、wave_10c 5、wave_10d 9、wave_10e_integration 22）；前端 250/250：unit 209 + contract 12 + ui 29；pnpm check/lint 0 errors、build PASS；platform-branches 含故障注入 PASS）；Codex R2 FAIL：残余 7 P0 / 10 P1 / 2 P2） | 10I 小步提交（c1bf482..932e38b） | 已完成 10I 小步提交并推送 origin/main；不开启 R3 |
| G-M1.0 | Promotion Gate 总评 (G-M1.0) | 3b805c5 | DONE_WITH_WAIVER | DONE_WITH_WAIVER | PASS_LOCAL / CODEX_R2_CAPPED | 11/11 本地门禁 PASS（Rust 340 passed / 1 ignored；前端 261 passed：unit 215 + contract 16 + ui 30；platform-branches 含故障注入 PASS）；macOS 真实 Tauri 桌面构建、12 秒冷启动存活与 TURRET_IPC_SMOKE=1 双向 IPC 冒烟 PASS；Codex R2 FAIL：残余 2 P0（R2-NEW-P0-01、P0-13）/ 9 P1 / 3 P2 + 门禁竞态 5b | 已以 DONE_WITH_WAIVER 放行进入 M1.1；残余项登记待后续硬化波次或灰宝另行安排 |
| G-M1.0 | a01 (慢 Shell / Windows CREATE_NO_WINDOW / 整树取消) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a02 (Normal / Unborn / Detached HEAD 与原地建分支) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a03 (Merge / Rebase / Cherry-pick / Revert 冲突出口) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a04 (并发打开 / 写锁队列 / index.lock / 版本不倒退) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a05 (定向监听 / 风暴防护 / 已追踪忽略项 / 纯读不改 Index) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a06 (两列状态 / 半选 / Space / Stage All / Unstage 往返) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a07 (Staged vs Unstaged 双基准 / 忽略空白 / 迟到响应丢弃) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a08 (三维阈值摘要与分块 / 二进制 / LFS 兜底 / Shiki Worker) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a09 (长标题正文不截断 / Hooks / --no-verify / 失败留全稿) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a10 (AI 上下文范围 / 均衡预算 / 凭据按需读取与零回读) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a11 (OpenAI 兼容 SSE / UTF-8 分片 / 外层 Fence / 超时) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a12 (AI 取消 / 手改优先 / 换仓与 Index 变更竞争 / 唯一终态) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a13 (窗口尺寸位置 / 三栏宽度 / Working Copy 上下比例 / 拔屏钳位) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a14 (macOS Menu Bar 与 Windows 原生菜单动作表 / 焦点优先级) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a15 (PNG / JPG / SVG / WebP / GIF / ICO 预览、宽高与安全) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | a16 (纯 Mode 100644/100755 / 纯重命名元数据卡 / 混合变更) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | U10 (本机 Tower 配对操作与 Turret AI 独验) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | Q0 + Q10 (纯粹工具审计与 M1.0 审计) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | P10 (冷启 < 500ms / 外部刷新 < 200ms / AI 本地处理 < 50ms / 内存 <= 150MB) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.0 | B 轨本地契约 (contract_platform_ / test:contract / platform_args / check:platform-branches) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11P | Wave Integration Gate (11P) | 3b805c5 | v11P-R2 | CAPPED_R2_DONE（11/11 本地门禁 PASS（cargo fmt --check / check --all-targets / clippy -D warnings / test --offline --locked：Rust 358 passed / 0 failed / 1 ignored（lib 251、acceptance 39、wave_10a 12+1 ignored、wave_10b 8、wave_10c 5、wave_10d 9、wave_10e_integration 26、wave_11p 8）；前端 276 passed：unit 225 + contract 21 + ui 30；pnpm check/lint 0 errors、build PASS；platform-branches 含故障注入 PASS））；Codex R1 (rollout-2026-12-22T17-40-07-01a29d1f-58eb-7103-bf09-1ac9550d68dd.jsonl) FAIL：0 P0 / 9 P1 / 10 P2；Codex R2 (rollout-2026-12-22T18-34-56-01a29d51-8ae2-7a03-9812-506e46f9e04b.jsonl) FAIL：R1 19 项 10 FIXED / 9 PARTIAL / 0 OPEN，新增 1 P1 / 7 P2 + 既有 1 P2，残余 0 P0 / 6 P1 / 12 P2 | 11P 小步提交（见 Git 历史） | 已完成 11P 小步提交并推送 origin/main；不开启 R3；残余项登记移交后续波次 |
| 11A | Exit Gate (11A.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11A | Exit Gate (11A.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11A | Exit Gate (11A.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11A | Exit Gate (11A.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11A | Wave Integration Gate (11A) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11B | Exit Gate (11B.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11B | Exit Gate (11B.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11B | Exit Gate (11B.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11B | Exit Gate (11B.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11B | Wave Integration Gate (11B) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11C | Exit Gate (11C.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11C | Exit Gate (11C.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11C | Exit Gate (11C.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11C | Exit Gate (11C.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11C | Wave Integration Gate (11C) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11D | Exit Gate (11D.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11D | Exit Gate (11D.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11D | Exit Gate (11D.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11D | Exit Gate (11D.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11D | Wave Integration Gate (11D) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 11I | Wave Integration Gate (11I) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | Promotion Gate 总评 (G-M1.1, 含 G-M1.0 累计回归: a01, a02, a03, a04, a05, a06, a07, a08, a09, a10, a11, a12, a13, a14, a15, a16) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b01 (Bookmarks / Init / Clone / 窗口聚焦 / linked worktree) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b02 (Refs 层级 / 差值 / 单击浏览 History / 双击 Checkout) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b03 (历史分页 / 连选 / Parent Diff / 根提交与合并提交) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b04 (Amend 原稿可逆 / 仅改说明 / 已推送提示 / 切换停 AI) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b05 (Fetch / Pull Merge / Pull Rebase / Push / Publish / 拒推) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b06 (前台 SSH / Askpass / GCM / GPG 与 SSH 签名 / LFS / Hooks) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b07 (分支新建 / 重命名 / 删除 / Checkout / Merge / Rebase) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b08 (Clone 实时阶段百分比解析 / 取消整树清半成品 / 交付竞争) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | b09 (单仓 git config --local 读写清除 user.name / user.email / commit.gpgSign) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | U11 (本机 Tower 配对操作, 含 U10 累计复查) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | Q0 + Q11 (纯粹工具审计与 M1.1 审计, 含 Q10 累计复查) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | P11 (Bookmarks 冷启 / 10,000 条基础历史滚动帧标准, 含 P10 累计复测) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.1 | B 轨本地契约 (contract_platform_ / test:contract / platform_args / check:platform-branches) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12P | Wave Integration Gate (12P) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12A | Exit Gate (12A.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12A | Exit Gate (12A.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12A | Exit Gate (12A.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12A | Exit Gate (12A.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12A | Wave Integration Gate (12A) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12B | Exit Gate (12B.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12B | Exit Gate (12B.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12B | Exit Gate (12B.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12B | Exit Gate (12B.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12B | Wave Integration Gate (12B) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12C | Exit Gate (12C.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12C | Exit Gate (12C.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12C | Exit Gate (12C.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12C | Exit Gate (12C.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12C | Wave Integration Gate (12C) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12D | Exit Gate (12D.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12D | Exit Gate (12D.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12D | Exit Gate (12D.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12D | Wave Integration Gate (12D) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12E | Exit Gate (12E.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12E | Exit Gate (12E.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12E | Exit Gate (12E.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12E | Wave Integration Gate (12E) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 12I | Wave Integration Gate (12I) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | Promotion Gate 总评 (G-M1.2, 含 G-M1.0 与 G-M1.1 累计回归: a01, a02, a03, a04, a05, a06, a07, a08, a09, a10, a11, a12, a13, a14, a15, a16, b01, b02, b03, b04, b05, b06, b07, b08, b09) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c01 (Unified / Split 切换 / 虚拟对齐行 / 忽略空白禁写) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c02 (Hunk 级 git apply --cached / --reverse 与 CRLF / 无尾换行) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c03 (写前来源指纹校验 / 外部同长度修改拒写与刷新) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c04 (Discard 确认 / 未跟踪废纸篓 / Ignore 追加规则) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c05 (Stash 创建含 -u / 列表预览 / Apply / Pop / Drop 身份校验) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c06 (历史 Checkout / 建分支与 Tag / 复制 SHA / Revert / 三种 Reset) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c07 (显式 --force-with-lease=<ref>:<expected_oid> 过期必拒) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c08 (Remotes Add / Edit Fetch & Push URL / Rename / Prune / Delete) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | c09 (Tags 轻量与签名附注创建 / Checkout / 本地远端删除 / Push Tags) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | U12 (本机 Tower 配对操作, 含 U10, U11 累计复查) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | Q0 + Q12 (纯粹工具审计与 M1.2 审计, 含 Q10, Q11 累计复查) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | P12 (500+ 变更 Split / 超大 Diff 展开与切换帧标准, 含 P10, P11 累计复测) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M1.2 | B 轨本地契约 (contract_platform_ / test:contract / platform_args / check:platform-branches) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20P | Wave Integration Gate (20P) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20A | Exit Gate (20A.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20A | Exit Gate (20A.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20A | Exit Gate (20A.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20A | Exit Gate (20A.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20A | Wave Integration Gate (20A) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20B | Exit Gate (20B.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20B | Exit Gate (20B.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20B | Exit Gate (20B.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20B | Exit Gate (20B.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20B | Wave Integration Gate (20B) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20C | Exit Gate (20C.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20C | Exit Gate (20C.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20C | Exit Gate (20C.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20C | Exit Gate (20C.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20C | Wave Integration Gate (20C) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20D | Exit Gate (20D.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20D | Exit Gate (20D.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20D | Exit Gate (20D.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20D | Wave Integration Gate (20D) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 20I | Wave Integration Gate (20I) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | Promotion Gate 总评 (G-M2, 含 G-M1.0, G-M1.1, G-M1.2 累计回归: a01, a02, a03, a04, a05, a06, a07, a08, a09, a10, a11, a12, a13, a14, a15, a16, b01, b02, b03, b04, b05, b06, b07, b08, b09, c01, c02, c03, c04, c05, c06, c07, c08, c09) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | d01 (行级选区 / Stage, Unstage, Discard Lines / 占位行与外写失效) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | d02 (彩色泳道提交图 / 跨页父边 / 多维过滤 / File History 与 Blame) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | d03 (Pointer Events 六类跨栏拖放与方向确认 / 取消零写) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | d04 (多操作撤销栈 / 二次修改预览 / 文本撤销不触发仓库命令) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | d05 (定时后台 Fetch / GIT_TERMINAL_PROMPT=0 / 与前台 lease 竞态) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | d06 (切分支与 Pull Auto-Stash / 失败定位与防重复应用) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | U20 (本机 Tower 配对操作, 含 U10, U11, U12 累计复查) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | Q0 + Q20 (纯粹工具审计与 M2 审计, 含 Q10, Q11, Q12 累计复查) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | P20 (10,000 条拓扑滚动 / 过滤滚动 / 行拖选与并发 Fetch 帧标准, 含 P10, P11, P12 累计复测) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M2 | B 轨本地契约 (contract_platform_ / test:contract / platform_args / check:platform-branches) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30P | Wave Integration Gate (30P) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30A | Exit Gate (30A.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30A | Exit Gate (30A.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30A | Exit Gate (30A.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30A | Exit Gate (30A.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30A | Wave Integration Gate (30A) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30B | Exit Gate (30B.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30B | Exit Gate (30B.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30B | Exit Gate (30B.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30B | Exit Gate (30B.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30B | Wave Integration Gate (30B) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30C | Exit Gate (30C.1) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30C | Exit Gate (30C.2) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30C | Exit Gate (30C.3) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30C | Exit Gate (30C.4) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30C | Wave Integration Gate (30C) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| 30I | Wave Integration Gate (30I) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | Promotion Gate 总评 (G-M3, 含全部前序累计回归: a01, a02, a03, a04, a05, a06, a07, a08, a09, a10, a11, a12, a13, a14, a15, a16, b01, b02, b03, b04, b05, b06, b07, b08, b09, c01, c02, c03, c04, c05, c06, c07, c08, c09, d01, d02, d03, d04, d05, d06) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | e01 (交互变基重排 / Squash / Fixup / Reword / Edit / Drop / 过期计划保护) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | e02 (冲突向导 / 动态来源语义 / 文件与区块选边 / 外部合并工具回读) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | e03 (子模块添加、初始化、更新、脏提示 / 书签跨组拖拽持久化) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | e04 (Quick Actions Cmd+Shift+A / Alt+Shift+A 与深浅色 Token 全覆盖) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | e05 (本机安装升级卸载 / CI 矩阵本地契约 / 跨端制品签收分离) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | U30 (安装版全量重走 U10, U11, U12, U20 与 U30 配对回放) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | Q0 + Q30 (纯粹工具审计与 M3 审计, 含 Q10, Q11, Q12, Q20 累计复查) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | P30 (本机最终安装版全量复跑 P10, P11, P12, P20 与包体 <= 15MB 验收) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |
| G-M3 | B 轨本地契约 (contract_platform_ / test:contract / platform_args / check:platform-branches / check:packages) | NONE | PENDING_EXECUTOR | PENDING | PENDING | NONE | NONE |

## DEFERRED_CROSS_HOST 待异构实机签收清单
| 来源门与用例 | 系统/架构/Hz 或 CI 目标 | 候选与产物摘要 | 未验原因 | 签收步骤及必交证据 | 责任人 | 状态 | 回执与日期 |
|---|---|---|---|---|---|---|---|
| 10P / G-M1.0 / G-M3 (a01, a14, U10, e05) | macOS 14+ Apple Silicon (arm64, 60Hz/120Hz) | v10P-3 (d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d, 当前宿主 macOS 27.3 26C62 arm64 @ 60.00Hz) | 60.00Hz 在当前开发宿主实测；120Hz 互补档位留待高刷显示器签收 | 在 macOS Apple Silicon 原生安装并运行 cargo test --locked --test acceptance、pnpm run test:contract、U10/U11/U12/U20/U30 与 P10/P11/P12/P20/P30 实机验收 | V (跨宿主签收) | DEFERRED_CROSS_HOST (PENDING) | NONE |
| 10P / G-M1.0 / G-M3 (a01, a14, U10, e05) | macOS 14+ Intel (x86_64, 60Hz/120Hz) | PENDING_EXECUTOR | 缺少 macOS Intel 原生主机链接与实机安装环境 | 在 macOS Intel 原生安装 Universal DMG，复跑全量夹具、异步 PATH、Keychain、U10/U11/U12/U20/U30 与 P10/P11/P12/P20/P30 | V (跨宿主签收) | DEFERRED_CROSS_HOST (PENDING) | NONE |
| 10P / G-M1.0 / G-M1.1 / G-M3 (a01, a14, b06, e05) | Windows 10 (x86_64, MSI/EXE, 60Hz/120Hz) | PENDING_EXECUTOR | 缺少 Windows 10 物理机与 MSVC SDK 原生运行时环境 | 在 Windows 10 安装 MSI 与 EXE，实测 WebView2、CREATE_NO_WINDOW 无黑框、GCM、Ctrl+Shift+A/Alt+Shift+A、U10/U11/U12/U20/U30 与 P10/P11/P12/P20/P30 | V (跨宿主签收) | DEFERRED_CROSS_HOST (PENDING) | NONE |
| 10P / G-M1.0 / G-M1.1 / G-M3 (a01, a14, b06, e05) | Windows 11 (x86_64, MSI/EXE, 60Hz/120Hz) | PENDING_EXECUTOR | 缺少 Windows 11 物理机与 MSVC SDK 原生运行时环境 | 在 Windows 11 安装 MSI 与 EXE，实测 WebView2、CREATE_NO_WINDOW 无黑框、GCM、Ctrl+Shift+A/Alt+Shift+A、U10/U11/U12/U20/U30 与 P10/P11/P12/P20/P30 | V (跨宿主签收) | DEFERRED_CROSS_HOST (PENDING) | NONE |
| G-M1.0 / G-M1.1 / G-M1.2 / G-M2 / G-M3 (P10, P11, P12, P20, P30) | 非当前宿主显示刷新率档位 (60Hz / 120Hz 互补档) | PENDING_EXECUTOR | 单台开发宿主仅具备单一原生刷新率，待实测补齐互补档位 | 在真实 60Hz 与 120Hz 显示器上分别记录 30 秒连续滚动帧间隔轨迹、p95 帧间隔与录屏证据 | V (跨宿主签收) | DEFERRED_CROSS_HOST (PENDING) | NONE |
| 30P / G-M3 (e05, .github/workflows/desktop.yml) | GitHub Actions (macOS Universal .dmg, Windows .msi / .exe) | PENDING_EXECUTOR | 缺少远端 CI 执行权限且未触发远端流水线 | 获授权后触发 desktop.yml，核对运行 ID、源提交、产物 SHA-256、Universal 双架构与 Windows 安装包校验 | C / V (跨宿主签收) | DEFERRED_CROSS_HOST (PENDING) | NONE |

## 审查与变更记录
| 轮次 | 输入候选摘要 | 目标版本 | 审查失败现场与变更原因 | 闭环修复与复验步骤 |
|---|---|---|---|---|
| 第 1 轮 | `5544925fd3a0f6c980281b36d58482e5e7d79bed02` | `v10P-2` | 独立审查发现 10P 首版存在 P0(4)/P1(11)/P2(3) 缺口（IPC 契约、平台适配器、UI 壳层与文档基线未完全闭环），从初始脚手架升级为 `v10P-2` | 已完成 P0(4)/P1(11)/P2(3) 修复并更新至 `v10P-2`，随后提交第 2 轮独立复验 |
| 第 2 轮 | `48382a9846173de4831e12a1568c17fbf9076cba616f8bed18a7d51d7de33cfe` | `v10P-3` | 第 2 轮复验发现：`lib.rs` 需单宏权威命令表与 `ai_generate_commit_message(..., on_event)`；`ipc-golden.json` 摘要模式 `diffResponse.lines` 必须为 `[]`、`totalChunks=7` 并拆分 `textDiffResponse`；需三栏比例字段与 900px 弹性防裁切及收紧右键/复制；`AppError::git_error`/`cancelled` 需携带重扫版本且 `sanitize_diagnostic` 覆盖 JSON/空格模式；需 `TURRET_IPC_SMOKE=1` 真实 Tauri 双向冒烟；`platform.rs` 需共用 `WindowsFlagsSink` 与 `\\?\UNC\`；`check-platform-branches.mjs` 需全量三元组差集与 3 项断线注入；`lint.mjs` 需 POSIX 路径；`perf.mjs` 需完整 `10P` 基线且 `P10`/`G-M*` 未采样必 exit 1；`PROGRESS.md` 头部/清单/表格/恢复指令存在自相矛盾 | 已完成第 3 轮（终极清零）代码、契约、测试与 `PROGRESS.md` 账本对齐修复（`v10P-3`，`d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d`）；外部执行器已实跑全部 16 项门禁（含 perf P10 预期 exit 1、cargo clippy -D warnings、cargo test 26/26、tauri build --no-bundle 与 TURRET_IPC_SMOKE=1 真实桌面二进制冒烟）全部 PASS，并已重算回填 45 个冻结文件 SHA-256（总 SHA-256=d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d），待 Codex R3 独立终验放行 |

| 10A 第 1 轮 | dcb87d7 -> 10A-R1 | v10A-R2 | Codex R1 (rollout-2026-12-21T21-03-44-01a298b3-5ea7-78f3-943e-16e83c33d657.jsonl, gpt-6.3-astra / ultra) 判定 FAIL：共 2 P0 / 10 P1 / 3 P2 = 15 项（含进程树监管、Git 环境隔离、共享 EnvFixState、状态机与 SSE/媒体夹具） | agy /teamwork (gemini-4-neon-xhigh) 实施 R2 修复，全部 11 项本地门禁全绿后送 R2 复验 |
| 10A 第 2 轮 | 10A-R2 | v10A-R3 | Codex R2 (rollout-2026-12-21T22-16-04-01a298f5-91f7-77a3-8256-60439d53d512.jsonl, gpt-6.3-astra / ultra) 判定 FAIL：R1 15 项关闭 6 项（P1-01/04/05/07、P2-01/02），余 9 OPEN（2 P0 / 6 P1 / 1 P2）+ 3 新增 P1（NEW-P1-01/02/03）共 12 项 | agy /teamwork (gemini-4-neon-xhigh) 实施 R3 封顶轮修复，修复 APFS 非 UTF-8 单测与 validate_git_args_within_root 顶层选项判断后，全部 11 项本地门禁 100% 全绿送 R3 终验 |
| 10A 第 3 轮（封顶） | aefb1812ed73b42ce3ccc013fdfd1914efb37855be52dfd750d51d2158596945 | v10A-R3 (CAPPED_R3_COMMITTED) | Codex R3 (rollout-2026-12-21T23-21-38-01a29931-ab75-7ec3-82a8-1206080f498d.jsonl, gpt-6.3-astra / ultra) 判定 FAIL：R1 已关闭 6 项无回归、10P 冻结契约零越界；R2 12 项关闭 4 项（P1-02/P1-09/P2-03/NEW-P1-02），余 8 OPEN（P0-01/P0-02/P1-03/P1-06/P1-08/P1-10/NEW-P1-01/NEW-P1-03）+ 4 新增（R3-NEW-P0-01/R3-NEW-P1-01/R3-NEW-P1-02/R3-NEW-P2-01）共 12 项（3 P0 / 8 P1 / 1 P2） | 达 3 轮封顶规则不再自动启动 R4；完成小步提交 cb41456 (10A.1)、0e87ace (10A.2)、e5c8ac8 (10A.3) 并登记未闭环清单交灰宝拍板 |
| 10A P0 补修第 1 轮 | 5e4402b -> 10A-P0FIX-R1 | v10A-P0FIX-R1 | Codex R1 (rollout-2026-12-22T00-30-21-01a29970-9429-7330-b437-1c21c668493f.jsonl, gpt-6.3-astra / ultra) 判定 FAIL：原 3 项 P0（P0-01/P0-02/R3-NEW-P0-01）仍存在剩余阻断，新增 Windows E0599（NEW-P0-01）、2 项 P1 回归（NEW-P1-01/NEW-P1-02）及 2 项测试质量缺陷（旁观进程/脱组孤儿） | agy /swarm (gemini-4-neon-xhigh) 实施第 2 轮精准补修并修复 2 处编译告警与 1 处 os.setsid() 测试脚本，11/11 本地门禁全绿后送 R2 终验 |
| 10A P0 补修第 2 轮（封顶） | 5e4402b -> 3c798c6 (10A-P0FIX-R2) | v10A-P0FIX-R2 (CAPPED_R2_COMMITTED) | Codex R2 (rollout-2026-12-22T01-27-37-01a299a4-ffc6-7813-82ab-eb106670819e.jsonl, gpt-6.3-astra / ultra) 判定 FAIL：核销 5/8（CLOSED: NEW-P0-01、NEW-P1-01、NEW-P1-02、测试缺陷 1、测试缺陷 2）；3 项 OPEN（P0-01 脱组孤儿关管后误确认；P0-02 顶层 --shallow-file 错位/组合短选项/init-db 别名/相对 git-dir；R3-NEW-P0-01 根 PID 复用收编/身份查询失败折叠退出/根 PGID 隔离）；新增 1 P0（R2-NEW-P0-01: Windows 异步读取 TaskAbortGuard Edition 2021 精确字段捕获提前析构）及 2 P1（R2-NEW-P1-01: Windows 分支 -D warnings 4 项诊断；R2-NEW-P1-02: Windows CreateProcessW 空 lpApplicationName 回退默认搜索）；11/11 本地门禁 PASS（Rust 87 passed / 1 ignored，前端 31/31，platform-branches 18/18 + 故障注入），5 文件授权边界与 10P 冻结基线零越界 | 达 P0 补修 2 轮封顶规则不再开启 R3；完成小步提交 408dd75 (10A.1)、8d69a88 (10A.2)、3c798c6 (10A.3) 并如实登记残余清单后推送 origin/main |

- **2026-12-22 03:45 (UTC+8) · 10B R1->R2（2 轮封顶）复验与交付**：10B.1–10B.4 全部 11 项本地门禁全绿（Rust 138 passed / 0 failed / 1 ignored：lib 108、acceptance 11、wave_10a 12+1 ignored、wave_10b 7；前端 45 passed：unit 29、contract 12、ui 4；`cargo fmt --check`/`check`/`clippy -D warnings`、`pnpm check:platform-branches` 含故障注入、`pnpm check`/`lint`/`build` 全通过）。Codex R1（`gpt-6.3-astra` / `ultra`，rollout `rollout-2026-12-22T02-43-32-01a299ea-813c-74b1-8be6-c4c3b129e903.jsonl`，报告 `/tmp/turret-10b-r1-review.txt`）报 4 P0 / 26 P1（展开 30 项）/ 9 P2。R2 经 agy `/swarm`（Neon XHigh）集中修复后，Codex R2（`gpt-6.3-astra` / `ultra`，rollout `rollout-2026-12-22T03-30-55-01a29a15-e2ff-7e40-a761-ec7a93ea3609.jsonl`，报告 `/tmp/turret-10b-r2-review.txt`）给出 `VERDICT: FAIL`（2 轮封顶）：**关闭 3/4 P0**（`P0-01` 同仓关闭重开单写队列、`P0-03` 双端零子进程原生 FFI 凭据、`P0-04` Unstaged Diff 关闭 `diff.autoRefreshIndex` 全部 CLOSED；R1 43 展开项共 25 CLOSED / 15 PARTIAL / 3 OPEN）；**残余项**：1 P0（`P0-02` 两个边界反例：`.git` 指针尾随空格归一化与固定快照读期间仓库切换 TOCTOU）、20 P1（14 原 P1 PARTIAL/OPEN + 6 R2 新增：`R2-NEW-P1-01` 水位锁内析构句柄自锁、`R2-NEW-P1-02` 未跟踪 Diff 读 Git 元数据/忽略文件、`R2-NEW-P1-03` Windows 普通文件虚假可执行差异、`R2-NEW-P1-04` 手工 Patch 路径原始字节边界、`R2-NEW-P1-05` macOS 空查询条件范围、`R2-NEW-P1-06` macOS 增查删钥匙串范围不一致）、4 P2（含 `R2-NEW-P2-01` Windows 密钥长度预检）。本次修改 `acceptance.rs`（2 条已实现 IPC 断言，Codex 核验 PASS）与 `platform.rs`（三端既有 `os_adapter` 纯增量 FFI，新增 0 条 `#[cfg]`，`check:platform-branches` PASS），未触碰 `Cargo.toml`/`Cargo.lock`/`ipc.rs`/`thresholds.rs`/`check-platform-branches.mjs`。

- **2026-12-22 05:50 (UTC+8) · 10C R1->R2（2 轮上限）终验与交付**：10C.1–10C.4 全部 11 项本地门禁全绿（cargo fmt --check / check --all-targets / clippy --all-targets -D warnings 全通过；cargo test 186 passed / 0 failed / 1 ignored（lib 151、acceptance 11、wave_10a 12+1 ignored、wave_10b 7、wave_10c 5）；check-platform-branches 18/18 + 故障注入 A1-A4/B1-B2 PASS；pnpm check 0 errors 0 warnings、lint 0 violations、build PASS；test:unit 47/47、test:contract 12/12、test:ui 4/4）。Codex R1（gpt-6.3-astra / ultra，rollout rollout-2026-12-22T04-37-37-01a29a52-f44f-7c40-bab0-044ea31bcaad.jsonl，报告 /tmp/turret-10c-r1-review.txt）给出 VERDICT: FAIL，2 P0 / 19 P1 / 16 P2。R2 经 agy /swarm（gemini-4-neon-xhigh）四写集并行修复，并补修 EMPTY_BLOB_OID 拼写、clippy/格式与前端静态检查问题，以及 Intent-to-Add 在工作区重命名检测下的漏判后，11 项门禁在最新代码上复跑全绿。Codex R2 终验（gpt-6.3-astra / ultra，turn_context 核验 model=gpt-6.3-astra、effort=ultra、sandbox=read-only，rollout rollout-2026-12-22T05-30-30-01a29a83-6072-75f0-bd5c-e7bfe8247e9b.jsonl，报告 /tmp/turret-10c-r2-review.txt）给出 VERDICT: FAIL，SUMMARY: P0=1, P1=19, P2=19；R1 37 项复核为 13 CLOSED / 19 PARTIAL / 5 OPEN（CLOSED：P0-02、P1-02、P1-04、P1-06、P1-09、P1-10、P1-13、P1-16、P1-17、P2-02、P2-05、P2-06、P2-08）。冻结边界：docs/PROJECT_SPEC.md、docs/IMPLEMENTATION_PLAN.md、Cargo.toml/Cargo.lock 未改，无新增平台 #[cfg]，无 tokio 宏；10P 冻结清单登记基线聚合 SHA-256 仍为 d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d，但当前文件聚合已因 10A/10B 授权改动（HEAD 909679b 即为 9cbe71c9fff73cae463e1f89d89eca44098e8e5373912b768e5dc13d3c0f7f4b）偏离；10C 相对 909679b 另改动 4 个冻结文件：ai/mod.rs、git/mod.rs（最小模块导出）、lib.rs（IPC 与监听生命周期接线，含测试夹具）、acceptance.rs（最小断言更新），当前工作区聚合 9b73d636270ef0f40beabda85d798eb33d8cae813b39e061b296cde245be84e4；Codex 将 ai/mod.rs 模块说明改动与 lib.rs 测试夹具记为 P2-01。**残余项（按 2 轮上限不再开启 R3，留待 10I 或后续硬化波次收敛）**：残余 1 P0（P0-01 AI 临时索引仍可能执行 Git 2.54 配置型 hook.<name>.command Hook）/ 19 P1（R1 部分关闭 11 + R2 新增 8：R2-NEW-P1-01..08）/ 19 P2（R1 未关闭 12 + R2 新增 7：R2-NEW-P2-01..07）；原生 notify 事件源受 Cargo.toml 冻结限制未交付；lib.rs repo_commit 仍为 10D.2 占位入口。已完成 10C 小步提交并推送 origin/main。

- **2026-12-22 07:40 (UTC+8) · 10D R1->R2（2 轮上限）终验与交付**：10D.1（reader.rs 双基准 Unified Diff、来源标识、忽略空白、二进制摘要与三维阈值分块）、10D.2（Composer.svelte / draft.svelte.ts 提交流程、草稿与流式预览分离，lib.rs 接入真实 repo_commit 与 Hook 实时脱敏输出）、10D.3（ai/client.rs OpenAI 兼容 SSE，curl 子进程过渡传输）、10D.4（settings.svelte.ts 与 GeneralSettings/AiSettings 设置面板）及集成验收（wave_10d.rs、10d-ai-stream-replay.json）完成。全部 11 项本地门禁在最新代码上全绿（cargo fmt --check / check --all-targets / clippy --all-targets -D warnings 全通过；cargo test 230 passed / 0 failed / 1 ignored（lib 186、acceptance 11、wave_10a 12+1 ignored、wave_10b 7、wave_10c 5、wave_10d 9）；check-platform-branches 18/18 + 故障注入 A1-A4/B1-B2 PASS；pnpm check 0 errors 0 warnings、lint 0 violations（16 src + 10 test）、build PASS；test:unit 76/76、test:contract 12/12、test:ui 4/4）。Codex R1（gpt-6.3-astra / ultra，read-only，rollout rollout-2026-12-22T06-17-34-01a29aae-74ea-7760-a3c6-9ae7e6b39024.jsonl，报告 /tmp/turret-10d-r1-review.txt）给出 FAIL，3 P0 / 23 P1 / 11 P2。R2 经 agy /swarm 并行修复后，11 项门禁复跑全绿。Codex R2 终验（gpt-6.3-astra / ultra，turn_context 核验 model=gpt-6.3-astra、effort=ultra、sandbox=read-only，rollout rollout-2026-12-22T07-24-39-01a29aeb-e133-7f53-b3f7-6cdb33aeba8f.jsonl，报告 /tmp/turret-10d-r2-review.txt）给出 VERDICT: FAIL，SUMMARY: P0=3, P1=21, P2=13；R1 37 项复核为 17 CLOSED / 19 PARTIAL / 1 OPEN（CLOSED：P0-02、P1-02、P1-03、P1-04、P1-06、P1-07、P1-10、P1-11、P1-12、P1-19、P1-20、P1-22、P2-01、P2-02、P2-06、P2-07、P2-09）。冻结红线：docs/PROJECT_SPEC.md、docs/IMPLEMENTATION_PLAN.md、src-tauri/Cargo.toml 零修改，platform.rs 外零目标平台条件编译，无 tokio select!/join!/try_join!，非 10D.2 的 NotImplemented 桩保留。**残余项（按 2 轮上限不再开启 R3，留待 10I 或后续硬化波次收敛）**：3 P0：P0-01 Base URL 路径参数/编码形式仍可携带明文凭据持久化并回显（含直接改 store.ai.baseUrl 后 saveGeneral 绕过）；P0-03 curl 仍按未经筛选的宿主 PATH 以裸名称查找；R2-NEW-P0-01 真实 Hook 输出中环境变量形式（OPENAI_API_KEY=）与连字符形式（X-Api-Key:）密钥未被脱敏即广播到 UI。21 P1：R1 部分关闭 12（P1-01 生产凭据功能未接入、P1-05 已发布版本与 Diff 来源可脱离、P1-08 大型 Diff 内存保护与完整展开、P1-09 混合二进制 TypeChange 丢正文、P1-13 Hook 订阅与提交启动竞态、P1-14 新 Index 未展示即可确认重试、P1-15 AI 身份与冻结上下文未完整绑定、P1-16 合法 Delta 后异常 EOF 仍 Completed、P1-17 未闭合 DONE 绕过事件完整性、P1-18 DNS 等待与外部销毁延迟释放、P1-21 Rust/TS 围栏 Unicode 空白差异、P1-23 a10 未覆盖实际设置装配）；R2 新增 9（R2-NEW-P1-01 检查与打开间链接替换竞态、R2-NEW-P1-02 同名目录替换后永久 StaleState、R2-NEW-P1-03 IPC 响应可达数 MiB、R2-NEW-P1-04 切仓后原仓提交未结算且跳过 Hook 选项可能带入下次提交、R2-NEW-P1-05 提交成功但 Index 版本不变时 AI 流停留 streaming、R2-NEW-P1-06 流式序号允许跳号缺帧仍可采纳、R2-NEW-P1-07 读取设置失败后保存其他分区覆盖 AI 配置、R2-NEW-P1-08 Hook 新事件绕开统一跨端契约与共享金样、R2-NEW-P1-09 截断 HTTP 错误正文可能回显密钥前缀）。13 P2：R1 未关闭 6（P2-03 同仓重挂后可采纳旧 Index 预览、P2-04 正文换行被改写、P2-05 缺失 localStorage 误报持久化成功、P2-08 URL/Model 校验跨端差异、P2-10 系统凭据同步读取阻塞 Tokio 任务、P2-11 重置后旧请求身份可复用）；R2 新增 7（R2-NEW-P2-01 含空格路径元数据多余 TAB、R2-NEW-P2-02 凭据写入与清除并发状态可能与 UI 相反、R2-NEW-P2-03 每个 Delta 重解析全部历史文本、R2-NEW-P2-04 冲突文件可能解析为空文本 Diff、R2-NEW-P2-05 AI 客户端正文处理与终态逻辑重复、R2-NEW-P2-06 建连超时与 HTTPS 加固测试覆盖误判、R2-NEW-P2-07 Git 路径设置未接入实际 Git 调用）。完成 10D 小步提交并推送 origin/main。

- **2026-12-22 15:15 (UTC+8) · 10I R1->R2（2 轮封顶）终验与交付**：10I 以 ea5deb4 为基线集中收敛 10A-10F 残余。Codex R1 (rollout-2026-12-22T13-33-45-01a29c3d-ce1f-79d1-9705-87899bc833ec.jsonl) FAIL（13 P0 / 10 P1 / 1 P2）；agy /swarm 第 2 轮定向修复后，R2 首轮门禁出现编译错误与测试失败，前序执行在中断前已完成对应修复（最后改动 14:45）；接力复核实测 11/11 本地门禁 PASS（cargo fmt --check / check --all-targets / clippy -D warnings / test --offline --locked：Rust 321 passed/0 failed/1 ignored（lib 228、acceptance 38、wave_10a 12+1 ignored、wave_10b 7、wave_10c 5、wave_10d 9、wave_10e_integration 22）；前端 250/250：unit 209 + contract 12 + ui 29；pnpm check/lint 0 errors、build PASS；platform-branches 含故障注入 PASS）。Codex R2 (rollout-2026-12-22T14-52-31-01a29c85-e807-7131-b95f-73b676bb3249.jsonl, gpt-6.3-astra ultra, read-only) 终验 FAIL：R1 24 项 13 FIXED / 8 PARTIAL / 3 OPEN，R2 新增 1 P0 / 5 P1 / 2 P2；残余 7 P0（P0-02 POSIX孤儿进程组 PARTIAL、P0-04 Base URL多层编码 PARTIAL、P0-06 连字符认证头脱敏 PARTIAL、P0-07 配置版本与生成绑定 PARTIAL、P0-10 旧布局继承新版本 PARTIAL、P0-13 a15六格式真解码假绿 PARTIAL、R2-NEW-P0-01 配置恢复失败可能把私有密钥发往默认端点）、10 P1（P1-03 PARTIAL、P1-04/P1-05/P1-09 OPEN、P1-10 PARTIAL、R2-NEW-P1-01..05）、2 P2（R2-NEW-P2-01/02）。硬红线全部 PASS。按 2 轮上限不开启 R3，残余项登记交由 G-M1.0 评审与灰宝裁决；另需补真实 Tauri 桌面构建、启动与双向 IPC 往返证据。

- **2026-12-22 17:10 (UTC+8) · G-M1.0 R1->R2（2 轮封顶）门禁收敛与终验**：G-M1.0 以 f9a7c57 为基线收敛 10I R2 残余 7 P0。R1：agy /swarm R1 修复后 11/11 本地门禁 PASS（Rust 331 passed / 1 ignored；前端 258 passed：unit 212 + contract 16 + ui 30），macOS 真实 Tauri 桌面构建 `pnpm exec tauri build --debug --no-bundle -- --offline --locked` 成功并冷启动存活，`contract_ipc_bidirectional_smoke_dispatch` 通过；R1 期间 cargo test 曾出现 2 项门禁竞态（5a platform.rs 未知持管者固定延迟、5b watcher.rs 快照先于 last_event_kind 发布），重跑后全绿。Codex R1 (rollout-2026-12-22T15-59-54-01a29cc3-9a9a-7123-8762-eecabb083fb6.jsonl, gpt-6.3-astra ultra, read-only) FAIL：7 P0 中 3 FIXED（P0-04、P0-06、P0-10）/ 4 PARTIAL（R2-NEW-P0-01、P0-02、P0-07、P0-13），残余 4 P0 / 9 P1 / 3 P2。R2：agy /swarm R2（约 16:11 启动，16:46 结束）定向收敛 4 项残余 P0 与 2 项门禁竞态；R2 首轮门禁 gateB 出现 cargo fmt 失败与 clippy private_interfaces 3 处（platform.rs os_adapter 内 `pub(crate)` 方法暴露私有 `ProcessStartTime`），接力修复为 `pub(super)` 并 `cargo fmt` 后，最终代码 gateC 11/11 本地门禁 PASS（cargo fmt --check / check --all-targets / clippy -D warnings / test --offline --locked：Rust 340 passed / 0 failed / 1 ignored（lib 242、acceptance 38、wave_10a 12+1 ignored、wave_10b 8、wave_10c 5、wave_10d 9、wave_10e_integration 26）；前端 261 passed：unit 215 + contract 16 + ui 30；pnpm check/lint 0 errors、build PASS；platform-branches 含 A1-A4/B1-B2 故障注入 PASS）。macOS 真实 Tauri 构建复跑成功（产物 src-tauri/target/debug/turret，16:53），`TURRET_IPC_SMOKE=1` 真实桌面运行时双向 IPC 冒烟 passed=true（13 条注册命令、ping/bootstrap/layout900px 正常），直接启动冷启动 12 秒存活无崩溃日志后正常退出。Codex R2 (rollout-2026-12-22T16-54-35-01a29cf5-aca6-7db1-9461-e75fb228fa3f.jsonl, gpt-6.3-astra ultra, read-only) 终验 FAIL：7 项 P0 逐项结果为 R2-NEW-P0-01 PARTIAL（未绑定拒绝与两阶段写入失败保护已落实，但保存密钥时表单端点未随请求提交、绑定取 Store 已保存 URL，实测表单显示私有端点而实际绑定默认 OpenAI；端点缺省时前端记为未绑定而后端继承 active 配置；元数据路径初始化失败分支未覆盖）、P0-02 FIXED、P0-04 FIXED（未回退）、P0-06 FIXED（未回退）、P0-07 FIXED、P0-10 FIXED（未回退）、P0-13 PARTIAL（SVG 已接入 xmllint 标准 XML 校验并消除错误声明假绿，但自然尺寸与 load 事件仍由内存宿主模拟，未取得真实 WebView 矢量渲染证据）；门禁竞态 5a FIXED、5b PARTIAL（原用例即时断言改为最多 3 秒轮询，仅工作区指纹变化分支仍先广播后补写指标）。最终残余 2 P0 / 9 P1 / 3 P2，另 1 项门禁竞态 5b。硬红线全部 PASS。Windows 原生项（WebView2 渲染、CREATE_NO_WINDOW、进程监管）为 DEFERRED_CROSS_HOST 待验。按 2 轮上限不开启 R3，G-M1.0 未签收，残余项登记为 DONE_WITH_WAIVER 候选交灰宝裁决；若灰宝豁免或安排补修闭环，下一步进入 11P（M1.1）。

- **2026-12-22 19:05 (UTC+8) · 11P R1->R2（2 轮上限）终验与交付**：11P 以 3b805c5 为基线，作为 M1.1 串行前置冻结书签、聚焦、Clone 进度、单仓身份、历史、Amend 与同步契约。G-M1.0 已以 DONE_WITH_WAIVER 放行进入 M1.1（残余 2 P0：R2-NEW-P0-01 保存密钥时表单端点未随请求提交、P0-13 SVG 真实 WebView 矢量渲染证据缺失，另 watcher.rs 门禁竞态 5b，均登记待后续硬化）。R1：agy /swarm R1 实现后送审。Codex R1 (rollout-2026-12-22T17-40-07-01a29d1f-58eb-7103-bf09-1ac9550d68dd.jsonl, gpt-6.3-astra ultra, read-only) FAIL：0 P0 / 9 P1 / 10 P2。R2：agy /swarm R2 定向修复（曾中途被外部中断，由续作蜂群于 18:22 完成），R2 后 11/11 本地门禁 PASS（cargo fmt --check / check --all-targets / clippy -D warnings / test --offline --locked：Rust 358 passed / 0 failed / 1 ignored（lib 251、acceptance 39、wave_10a 12+1 ignored、wave_10b 8、wave_10c 5、wave_10d 9、wave_10e_integration 26、wave_11p 8）；前端 276 passed：unit 225 + contract 21 + ui 30；pnpm check/lint 0 errors、build PASS；platform-branches 含故障注入 PASS）（收尾时以 gateD 复跑再次 11/11 全绿，测试数一致）。Codex R2 (rollout-2026-12-22T18-34-56-01a29d51-8ae2-7a03-9812-506e46f9e04b.jsonl, gpt-6.3-astra ultra, read-only) 终验 FAIL：R1 19 项 10 FIXED（P1-05/06/07/08、P2-01/03/07/08/09/10）/ 9 PARTIAL（P1-01/02/03/04/09、P2-02/04/05/06）/ 0 OPEN；R2 新增 1 P1 / 7 P2，另发现既有 1 P2。最终残余 0 P0 / 6 P1（P1-01 流式通道绑定错误时合法帧全量丢失 PARTIAL、P1-02 无效通道仍能通过 PARTIAL、P1-03 慢克隆夹具外来文件识别与无覆盖交付缺口 PARTIAL、P1-04 真实限速已接通但取消证明不足 PARTIAL、P1-09 整数边界尚未全面统一 PARTIAL、R2-P1-01 进程树退出未确认时仍删除暂存目录） / 12 P2（P2-02/P2-04/P2-05/P2-06 PARTIAL、R2-P2-01 残缺终帧可提前锁死新 Channel、R2-P2-02 新增 Commit Diff 校验导致既有 M1.0 含制表符等合法文件名被拒、R2-P2-03 根提交 Parent JSON 序列化不一致、R2-P2-04 Commit Detail 与 Parent Diff 金样统计矛盾、R2-P2-05 Commit OID 校验允许可变引用、R2-P2-06 流式帧守卫双端语义差异、R2-P2-07 Clone 进度探针依赖宿主语言环境、P2-EX-01 局部配置读取失败可能被判为未设置）。硬红线：规格/计划/Cargo.toml/package.json 未改、Tokio 与平台条件编译合规、35 命令与 45 DTO/243 字段声明一致、RepoIdentity 三键白名单与宿主配置隔离 PASS；Rust ↔ TS ↔ JSON 实际契约、Clone 终态互斥、Clone 独占暂存与无覆盖交付、整树退出后清理、夹具无伪绿 5 项 FAIL。Codex 建议暂缓签收 11P。按 2 轮上限不开启 R3，11P 以 CAPPED_R2_COMMITTED 提交，残余项登记移交后续波次收敛；下一步进入 11A。

## 本地检查点与恢复
| 事务 ID | 对应门 | 父 SHA | 候选摘要 | 校验结果 | 本地 Commit SHA | 下一步 |
|---|---|---|---|---|---|---|
| TX-10P-001 | 10P Wave Integration Gate | 31414ea77ce0ad20281b36d58482e5e7d79bed02 | v10P-3 (d4fd05b75b0744b0210c1e2d34b7e82b4393438bb4ba739415173b27f4b52e6d) | CAPPED_R3_COMMITTED（R1 FAIL -> R2 FAIL -> R3 封顶，16/16 本地门禁 PASS，Codex R3 未关闭项已登记跳过清单） | dcb87d7 | 已完成 10P 小步提交并进入 M1.0 10A |
| TX-10A-001 | 10A Wave Integration Gate | dcb87d7 | v10A-R3 (aefb1812ed73b42ce3ccc013fdfd1914efb37855be52dfd750d51d2158596945) | CAPPED_R3_COMMITTED（R1 FAIL -> R2 FAIL -> R3 封顶，11/11 本地门禁 PASS，Codex R3 核销 4/12，余 3 P0 / 8 P1 / 1 P2 登记交灰宝拍板） | cb41456, 0e87ace, e5c8ac8 | 待灰宝拍板：先补修 3 项 P0（P0-01/P0-02/R3-NEW-P0-01）或豁免进入 M1.0 10B |
| TX-10A-002 | 10A P0 Targeted Fix (R1-R2 Capped) | 5e4402b | v10A-P0FIX-R2 (408dd75..3c798c6) | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 核销 5/8：NEW-P0-01/NEW-P1-01/NEW-P1-02/2测试缺陷 CLOSED；余 P0-01/P0-02/R3-NEW-P0-01 OPEN + 新增 R2-NEW-P0-01 及 R2-NEW-P1-01/02 登记待决策） | 408dd75, 8d69a88, 3c798c6 | Codex 判断暂不具备无豁免进入 10B 前提；已登记残余清单并推送 origin/main，待继续清零上述 P0 或带豁免推进 M1.0 10B |
| TX-10B-001 | 10B Wave Integration Gate (R1-R2 Capped) | d073d20 | v10B-R2 (be16308..0cab24b) | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 关闭 P0-01/P0-03/P0-04，R1 25/43 CLOSED；余 P0-02 2 个边界反例、20 P1、4 P2 登记待审阅） | be16308, 5c203f0, aab82f6, 9ff5267, 0cab24b | 已完成 10B 小步提交并推送 origin/main；可按需先补修 P0-02 或带豁免清单推进 M1.0 10C |
| TX-10C-001 | 10C Wave Integration Gate (R1-R2 Capped) | 909679b | v10C-R2 | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 FAIL：R1 13/37 CLOSED，残余 1 P0 / 19 P1 / 19 P2 登记留待 10I 或后续硬化波次） | 10C 小步提交（见 Git 历史） | 已完成 10C 小步提交并推送 origin/main；不开启 R3，可按需在 10I 收敛残余项 |
| TX-10D-001 | 10D Wave Integration Gate (R1-R2 Capped) | ed49f77 | v10D-R2 | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 FAIL：R1 17/37 CLOSED，残余 3 P0 / 21 P1 / 13 P2 登记留待 10I 或后续硬化波次） | 10D 小步提交（见 Git 历史） | 已完成 10D 小步提交并推送 origin/main；不开启 R3，可按需在 10I 收敛残余项 |
| TX-10E-001 | 10E Wave Integration Gate (R1-R2 Capped) | 9169283 | v10E-R2 | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 FAIL：R1 13/33 CLOSED，残余 4 P0 / 21 P1 / 6 P2 登记留待 10I 或后续硬化波次） | 10E 小步提交（见 Git 历史） | 已完成 10E 小步提交并推送 origin/main；不开启 R3，可按需在 10I 收敛残余项 |
| TX-10F-001 | 10F Wave Integration Gate (R1-R2 Capped) | 9523bd7 | v10F-R2 | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 FAIL：R1 11/23 FIXED + 12 PARTIAL + R2 新增 9 项，残余 8 P0 / 7 P1 / 6 P2 登记留待 10I 集中收敛） | 10F 小步提交（见 Git 历史：73eafdb..a00ec57） | 已完成 10F 小步提交并推送 origin/main；不开启 R3，全部残余项移交 10I 硬化波次 |
| TX-10I-001 | 10I Wave Integration Gate (R1-R2 Capped) | ea5deb4 | v10I-R2 | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 FAIL：R1 13/24 FIXED + 8 PARTIAL + 3 OPEN + R2 新增 8 项，残余 7 P0 / 10 P1 / 2 P2 登记待 G-M1.0 裁决） | 10I 小步提交（见 Git 历史：c1bf482..932e38b） | 已完成 10I 小步提交并推送 origin/main；不开启 R3 |
| TX-G-M1.0-001 | G-M1.0 Gate Convergence (R1-R2 Capped) | f9a7c57 | vG-M1.0-R2 | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 FAIL：7 P0 中 5 FIXED / 2 PARTIAL，残余 2 P0（R2-NEW-P0-01、P0-13）/ 9 P1 / 3 P2 + 门禁竞态 5b，登记待灰宝裁决） | G-M1.0 小步提交（见 Git 历史） | 已完成 G-M1.0 小步提交并推送 origin/main；不开启 R3；下一步 11P（M1.1）待灰宝裁决 |
| TX-11P-001 | 11P Wave Integration Gate (R1-R2 Capped) | 3b805c5 | v11P-R2 | CAPPED_R2_COMMITTED（11/11 本地门禁 PASS；Codex R2 FAIL：R1 10/19 FIXED + 9 PARTIAL + R2 新增 8 项 + 既有 1 项，残余 0 P0 / 6 P1 / 12 P2 登记移交后续波次） | 11P 小步提交（见 Git 历史） | 已完成 11P 小步提交并推送 origin/main；不开启 R3；下一步 11A |

未交回写权限 / 待接线 ID / 失败现场 / 重试条件 = 未交回写权限: NONE / 待接线 ID: 11A (M1.1 注册、聚焦、关闭释放及 Open Quickly) / 失败现场: 11P 达 2 轮上限（Codex R2 FAIL；残余 0 P0 / 6 P1 / 12 P2，详见 /tmp/turret-11p-codex-r2-result.md） / 重试条件: 11P 残余项随 11A–11D 实现或后续硬化波次收敛，是否追加补修由灰宝裁决
下一波次唯一启动指令 = G-M1.0 已以 DONE_WITH_WAIVER 放行进入 M1.1；11P 已达 2 轮上限并提交（Codex R2 FAIL，残余 0 P0 / 6 P1 / 12 P2 已登记）；下一步进入 11A（M1.1）
