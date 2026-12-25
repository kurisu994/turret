---
name: 15-testing-gates
description: 隔离 Git 夹具、契约金样、UI 测试和门禁证据
paths:
  - "src-tauri/tests/**"
  - "src-tauri/src/tests.rs"
  - "src-tauri/src/**/tests.rs"
  - "src-tauri/src/**/tests/**"
  - "src-tauri/src/platform/platform_args.rs"
  - "tests/**"
  - "scripts/*.mjs"
---

# 测试与门禁

## 选入口

- `src-tauri/tests/acceptance.rs` 注册契约、`cases/a.rs` 与 `cases/b.rs`，`cases_a.rs` 仅占位。波次回归用 `wave_*.rs`（含 `wave_11c.rs`）。复用 `support/` 下的仓库、传输和 SSE 夹具。
- `tests/unit/` 做定向回归。`tests/contract/` 与 Rust 共享 `tests/fixtures/contracts/` 金样。核对双向序列化和错误路径，禁止弱化断言。
- `tests/ui/a-shared.ts` 在 Node 中提供内存宿主，`tests/ui/source-modules.ts` 为自定义渲染器加载 `src/app/`、`src/components/` 下真实的 TS 模块。媒体测试依赖 `dwebp`、`ffmpeg`、`xmllint`，显示效果另验 WebView。部分 Git 夹具需 Python 3。

## 隔离是验收前提

1. 独立临时根、测试分支、固定身份和时间，隔离构建目录、端口、凭据命名空间。禁止直接对开发仓、用户工作仓及其共享 refs 的 worktree 做 Git 操作测试。远端用本地 bare 仓和 A、B 双克隆，AI 用本地可控 SSE 服务与假凭据。
2. 清除子进程继承的 Git 环境，再设置隔离的 `HOME`、`USERPROFILE`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_SYSTEM` 和 `GIT_CONFIG_NOSYSTEM=1`。宿主 `~/.gitconfig` 只允许既有摘要审计，不能写入、打印或保留原文。
3. 参考 `wave_11p.rs`、`wave_11a.rs`、`wave_11b.rs`、`wave_11c.rs`，通过 `AppState::with_data_dir` 注入 `active-app-data`，核对实际生效路径。另建互不相交的 `decoy-app-data`，比对诱饵 `bookmarks.json` 的存在性、长度与摘要。测试及外部门禁脚本均禁止访问真实应用数据目录，包括 `shasum` 等只读探针。
4. 独立探针设置 `GIT_OPTIONAL_LOCKS=0`，前后采集 `git status --porcelain=v2 -z --branch`、`git ls-files --stage -z`、两侧二进制 Diff、HEAD、refs 和目标文件字节。验证外部改写、拒推、冲突、取消时的真实副作用及清理。用屏障控制时序，避免依赖固定睡眠。

## 如何判定

分支主流程按[实施计划](../docs/IMPLEMENTATION_PLAN.md#第一阶段验收顺序)定向验收。`tests/ui/b.test.ts` 是内存 UI，`b07_branch` 在隔离仓运行真实 Git，二者均非真实桌面验收。`AppState::with_data_dir` 仅隔离使用该实例的测试，不能据此推定普通桌面进程也使用临时目录。完整门禁见 [AGENTS.md](../AGENTS.md)。

- 测试同样受 `lint.mjs` 的双重断言禁令和 `check-platform-branches.mjs` 的平台白名单约束。新增检查用故障样本证明能拦截错误。
- `scripts/perf.mjs` 仅 `10P` 输出 `BASELINE_FROZEN_ONLY`。`tests/perf/` 的预检与预算不能替代实机采样。正式阶段未采样时应显式失败。
- 记录候选版本、命令、退出码、匹配和跳过数、前后真值及脱敏证据位置。零匹配、跳过或重试成功不能代替通过。缺异机实测单列 `DEFERRED_CROSS_HOST`。原始诊断和截图留在被测仓库外。
