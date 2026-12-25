---
name: 12-ipc-contracts
description: Rust 与 TypeScript 的命令注册、DTO、流式事件和契约校验
paths:
  - "src-tauri/src/lib.rs"
  - "src-tauri/src/commands.rs"
  - "src-tauri/src/commands/**"
  - "src-tauri/src/tauri_commands.rs"
  - "src-tauri/src/ipc*.rs"
  - "src-tauri/src/ipc/**"
  - "src-tauri/src/ipc_m11/**"
  - "src/lib/ipc*.ts"
  - "src/lib/ipc/**"
---

# IPC 契约

## 从注册追到调用端

1. `lib.rs` 由 `with_ipc_commands!` 同时生成 `REGISTERED_IPC_COMMANDS` 和 `tauri::generate_handler!`。核对实际处理器及窗口上下文，已注册入口也可能返回标有计划波次的 `NotImplemented`。
2. `ipc.rs` 和 `ipc_m11.rs` 保留对外导出路径。基础 DTO 在 `ipc/contract.rs`，诊断脱敏在 `ipc/sanitize/`，扩展契约、校验和进度事件在 `ipc_m11/`。按 Serde 属性核对 JSON，`AppError` 字段是 camelCase，`AppErrorCode` 是 PascalCase。区分字段缺失、`null`、空串和 `false`。
3. 仅 `src/lib/ipc.ts` 直接访问 `@tauri-apps/api`。在 `src/lib/ipc/protocol.ts` 核对 `IPC_COMMANDS`、参数与响应映射，在入口核对 `invokeCommand` 和通道封装。`ipc_m11.ts` 通过基础层调用，避免顶层访问循环导入的运行时值。禁止另建影子 DTO 或用双重断言掩盖错误。
4. 修改契约先列受影响消费者、兼容方式与补测项，再协调两端、注册表和 `tests/fixtures/contracts/`。历史单页上限 1,000，写入预期状态版本下限 1。JS 边界检查安全整数并兼顾 Rust 具体类型范围。路径、OID、可选父节点与分片偏移都要做往返验证。新增或调整字段（如 `BranchDeleteRequest.expectedOid`）须同步更新 `m11-golden.json` 与双端正反向测试。

## 流式调用与错误

- Rust `on_event` 对应前端 `onEvent`。每次调用单独绑定 Channel，先验帧类型和身份再推进 `seq`。AI 增量带 `requestId`、`operationId`，Clone 和同步各用专属帧。同步可发 `authWaiting`，未知进度保留 `null`。
- `completed`、`failed`、`cancelled` 互斥。测试乱序、重复、跨任务帧和终态之后的帧。创建通道失败、操作结束、切窗与卸载都要释放订阅和忙碌态。Clone 取消走 `repo_clone_cancel`，同步取消经 `action_dispatch` 的 `operation.cancel:<operationId>`。取消请求返回不代表进程已退出。
- 同步返回的 `rejectedNonFastForward`、`hasConflicts` 与 `refreshFailed` 要分别判断。即使刷新失败也要保留操作结论。快照和引用树都要校验当前仓库、会话与版本。
- 错误保留可重试性、操作 ID、已知的最新版本和诊断上下文。字符串走 `sanitize_diagnostic`，嵌套详情走 `sanitize_json_value`，不得泄露凭据或原始私有内容。

## 验证

`ipc-commands.json` 核对命令，`ipc-golden.json` 和 `m11-golden.json` 核对序列化，`actions-expected.json` 核对动作。按 [AGENTS.md](../AGENTS.md) 跑双端契约。接线改动另用 `TURRET_IPC_SMOKE=1` 验证桌面往返，再实测改动的命令。
