---
name: 10-git-engine
description: Git 只读扫描、仓库会话、写队列与 Diff 分片
paths:
  - "src-tauri/src/git/**"
  - "src-tauri/src/repo_manager.rs"
  - "src-tauri/src/repo_manager/**"
  - "src-tauri/src/watcher.rs"
  - "src-tauri/src/watcher/**"
  - "src-tauri/src/thresholds.rs"
---

# Git 引擎

## 先确定仓库与读基准

- `git/state.rs` 解析工作区、gitdir、共享目录与 HEAD。`HeadKind` 和进行中操作分开表达，状态横幅按后端返回的允许动作提供出口。
- `repo_manager.rs` 按规范路径去重，管理打开保留位、窗口绑定和书签。迟到的关闭与取消不得清理新会话。linked worktree 独立 gitdir，可共享 refs。
- `git/reader.rs` 结合文件与系统 Git 读取。只读 CLI 禁用可选锁，保留 `GitRawPath` 与显示路径的区别，使用 NUL 分隔结果处理空格、制表符和非 UTF-8 字节。Index 和工作区两列独立，部分暂存必须能看到两个基准。
- `watcher.rs` 使用标准库和 Tokio 定向探测、合并事件，排除对象库。监控 HEAD、index、refs、进行中标记和工作区，保留已追踪忽略文件的校验。聚焦和手动刷新可补扫。不得从文件事件直接拼装 Git 状态。

## 修改写路径时逐步核对

1. 已打开仓库经 `RepoHandle` 的 `execute_write` 系列接口排队。同仓串行，独立仓可并行。锁内再次核对会话、预期版本和磁盘状态。遇外部 `index.lock` 返回 `ExternalLock`，不得删除。
2. `git/cli_writer.rs` 用独立 argv 传目标和选项，文件参数用字面路径并隔开选项。遵从本机 Git 的 Hooks、签名与认证。分开表达 Fetch 与 Prune、Push 与 Publish，拒推不得升级强推。不能从上游读取失败推断用户要建立跟踪。
3. 成功、失败、取消后都要重读 HEAD、Index 和工作区。发布推进 `stateVersion`，Index 内容指纹改变才推进 `indexVersion`。保留原操作错误和重扫错误。若标记 `needs_recovery`，检查 `recover_snapshot` 路径和下一次写入，不能只清前端忙碌态。
4. Init / Clone 尚无仓库句柄时按目标路径互斥。成功交付不得覆盖已有路径。取消时先确认进程树退出，再验证独占目录、文件归属及是否被替换。无法确认时保留并报告位置，不能只按文件名或长度判断可删。
5. 分支强制删除须在写锁内核对 `expectedOid`，经 `update-ref` 删引用须带 `--no-deref` 防误删符号引用目标；Merge 与 Rebase 须保护被忽略本地文件；普通删除与检出须完整检查上游状态及 linked worktree（含 Rebase、Bisect）占用。单仓身份仅允许通过 `git config --local` 读写 `user.name`、`user.email`、`commit.gpgSign`，写前核对 `expectedConfigVersion` 与 `expectedCommonGitDirPath`。

## Diff 边界与回归

`thresholds.rs` 在超过 3,000 行、512 KiB 或单行 2,000 个 Unicode 标量时返回摘要。每片最多 500 行、128 KiB。按字节偏移取片，禁止用 UI 行号重建内容。图片区分新旧句柄，纯权限或重命名显示元数据。

改阈值核对 `tests/fixtures/contracts/thresholds.json`。写队列测同仓竞争、外部锁、取消重开及重扫失败。参考 `wave_11a.rs` 的多仓和 Clone、`wave_11b.rs` 的同步、`wave_11c.rs` 与 `cases/b.rs` 的分支与验收用例。
