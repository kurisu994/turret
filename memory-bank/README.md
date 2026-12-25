# Turret 记忆银行

先读 [项目共识](00-project.md)，再按当前分支读 `active/<branch>.md`。接手 `main` 时看 [主线目标与验收](active/main.md)，实际门禁和历史检查点以 [进度账本](../docs/PROGRESS.md) 为准。需要开发命令看 [根 README](../README.md)，协作与提交规则看 [AGENTS.md](../AGENTS.md)。

本文缺失相关条款或与项目入口冲突时，回查 `/Users/kurisu/develop/Agent/rules/memory-bank.md` 或 `memory-bank-generation` 技能内置的 `references/methodology.md`。

## 路径映射表

各领域按仓库相对路径匹配。表内行从 `1X-*.md` 的 frontmatter 提取。新增、拆分或改名时先用 `fd` 或 `rg` 核实匹配，保持 `name` 与文件名主干相同，再重新抽取并验证注入。

| 规范 | 适用内容 | paths |
| --- | --- | --- |
| `10-git-engine.md` | Git 只读扫描、仓库会话、写队列与 Diff 分片 | `src-tauri/src/git/**` `src-tauri/src/repo_manager.rs` `src-tauri/src/repo_manager/**` `src-tauri/src/watcher.rs` `src-tauri/src/watcher/**` `src-tauri/src/thresholds.rs` |
| `11-desktop-platform.md` | Tauri 启动、窗口权限、系统环境与进程监管 | `src-tauri/src/main.rs` `src-tauri/src/desktop.rs` `src-tauri/src/desktop/**` `src-tauri/src/platform.rs` `src-tauri/src/platform/**` `src-tauri/src/env_fix.rs` `src-tauri/src/env_fix/**` `src-tauri/Cargo.toml` `src-tauri/build.rs` `src-tauri/tauri.conf.json` `src-tauri/capabilities/*.json` |
| `12-ipc-contracts.md` | Rust 与 TypeScript 的命令注册、DTO、流式事件和契约校验 | `src-tauri/src/lib.rs` `src-tauri/src/commands.rs` `src-tauri/src/commands/**` `src-tauri/src/tauri_commands.rs` `src-tauri/src/ipc*.rs` `src-tauri/src/ipc/**` `src-tauri/src/ipc_m11/**` `src/lib/ipc*.ts` `src/lib/ipc/**` |
| `13-ai-commit.md` | AI 提交范围、端点与凭据绑定、SSE 解析和取消 | `src-tauri/src/ai/**` |
| `14-svelte-frontend.md` | Svelte 应用壳、三栏交互、版本化状态与虚拟列表 | `src/*.ts` `src/*.svelte` `src/app.css` `src/app/**` `src/components/**` `src/stores/**` `src/lib/actions.ts` `src/lib/actions/**` `index.html` `svelte.config.js` `vite.config.ts` `tsconfig.json` `package.json` `pnpm-workspace.yaml` |
| `15-testing-gates.md` | 隔离 Git 夹具、契约金样、UI 测试和门禁证据 | `src-tauri/tests/**` `src-tauri/src/tests.rs` `src-tauri/src/**/tests.rs` `src-tauri/src/**/tests/**` `src-tauri/src/platform/platform_args.rs` `tests/**` `scripts/*.mjs` |

`*` 和 `?` 不跨目录，`**` 可跨目录。`00-project.md` 不配 `paths`，需主动阅读。Claude Code 在操作后注入，Antigravity 在操作后暂存并于下次调用前无打断注入，Codex 和 OpenCode 在操作前命中时可能先拦截一次，读完规范后可重试原操作。同会话同一份规范按内容去重，内容变化后重注。没有 hook 或未触发时按上表手动查阅。

单份规范用 `wc -m` 检查，保持少于 9,000 字符，建议少于 8,000。单次注入预算为 9,500 字符，包含包裹文本。超限时按路径拆分，遇到只显示索引的规范要打开全文。

## 四层写入约定

1. **共识层**。`00-project.md` 放稳定的定位、边界与术语，`1X-*.md` 放领域约定。团队通过 PR 审阅改写，冲突时人工对齐，不用 `--ours` 强行覆盖。
2. **任务层**。`active/<branch>.md` 一分支一份，由该分支负责人更新目标、验收标准和备注。任务完成后将值得保留的决定归档，移除已结束的任务记录。
3. **个人层**。`journal/<dev>.md` 仅本人在核实归属后追加有效进展或可复用经验。每段结尾留一个空行，保留历史，配合 `merge=union` 合并。身份判定见下文。
4. **归档层**。`archive/YYYY-MM/<task-slug>.md` 保存已完成任务的背景、决定、理由和验证依据。按完成月份新增，写完不改历史。

禁止把从任务或个人日志自动汇总的派生表放入仓库。需要查看进展时直接读对应源文件。

## 写入门槛

- 仅记录值得跨会话保留的实质进展、重要决策、可复用结论和未解决阻塞。
- 纯查询、无变化的例行检查，以及没有新结论的重复验证，不修改任何记忆文件。
- 有有效增量时只更新内容所属的必要层；不要为完成收尾而追加流水，也不把同一内容重复抄到各层。
- 不因采用本门槛而删除已有历史记录。

## 个人日志归属

写入 `journal/<dev>.md` 前，先确认本次任务的开发者身份；同一任务内已核实且用户、仓库或身份配置未变时可以复用结果。现有个人日志以各文件开头记载的归属为准，不互相复用。

1. 优先采用用户明确指定的日志身份或项目已有的身份映射。没有明确归属时，在**当前仓库**执行以下只读命令，核对有效作者身份及配置来源，不只读取全局配置：
   ```bash
   git var GIT_AUTHOR_IDENT
   git config --show-origin --get-regexp '^user\.(name|email)$'
   ```
2. Git 身份是开发者归属的证据，不等于登录者身份。若与用户说明、项目映射冲突，核对仓库/工作树配置及作者环境变量覆盖；不能用工作目录名、系统用户名、已有日志文件名或最近提交作者单独认定当前用户，也不要修改 Git 配置来迎合某个日志文件。
3. 将已确认身份与项目映射或现有日志中明确记载的归属对应，匹配后才追加。没有对应文件时创建本人的新日志，不复用他人的文件；无命名约定时用已核实的开发者名转小写、空白替换为 `-`，文件名不得包含路径分隔符。同名文件归属不明或冲突时先确认，不覆盖。
4. 新建日志注明开发者名、核实日期和身份来源即可，不必复制完整邮箱等个人资料。无法查询 Git、配置为共享/机器人身份或检查后仍有歧义时，先完成不依赖个人归属的工作，再向用户确认日志身份；确认前不写任何个人日志。
5. 个人日志只追加且段末留空行，不搬运他人历史。若误写发生在本任务内，只撤销可确认由自己加入的内容，保留原有记录；不要为纠正身份而重写整份日志。
