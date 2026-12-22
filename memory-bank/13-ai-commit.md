---
name: 13-ai-commit
description: AI 提交范围、端点与凭据绑定、SSE 解析和取消
paths:
  - "src-tauri/src/ai/**"
---

# AI 提交说明

生成只提供草稿，表单和预览归前端。不得自动暂存、提交或持有写锁等待网络。

## 提取范围

`context.rs` 从 `FixedIndexSnapshot` 构造隔离的 Git 读取环境，使用临时 `GIT_INDEX_FILE`。生成范围与界面选中的文件、Diff 分片及是否忽略空白无关。

| 模式 | 比较基准 |
| --- | --- |
| 普通或 Detached HEAD | 固定的 HEAD 对象与 Index |
| Unborn 首次提交 | 空树与 Index，不能 Amend |
| Amend | 被修正提交的首父与 Index，真正的根提交用空树 |

从提交对象读取原始父节点。浅克隆缺少首父或首父树不可读时应报错，禁止误当作根提交。保留路径、删除、重命名和二进制信息。按用户预算做摘要与裁剪，不按文件名过滤，不混入未暂存内容。

## 端点与凭据

- `client.rs` 统一规范化 Base URL 与端点指纹。非回环地址默认要求 HTTPS。HTTP 走标准库 TCP，HTTPS 通过 `platform.rs` 定位受信任的系统 `curl`，使用受控环境与标准输入传入配置和请求体。禁止将敏感载荷放到命令行、临时文件或诊断里。
- `keychain.rs` 封装 macOS Keychain 和 Windows Credential Manager。设置页只能提交、清除和查询配置状态。应用数据目录的 `ai-secret-metadata.json` 只保存非敏感元数据。系统凭据按需读取，短期缓存要随更新和清除失效。
- 检查编辑中端点、已保存配置版本、凭据绑定和实际发送目标是否一致。重点覆盖未保存 URL、切换窗口、端点缺省与元数据写入失败。状态有歧义时不得静默发往其他端点。

## 流式会话

- 请求创建时固定请求 ID、仓库、Index 版本、模式、基准与草稿修订。手动编辑、停止、切换仓库或 Amend、暂存内容改变都应中止底层请求并拒收旧帧。保留用户原稿。
- `SseIncrementalDecoder` 处理跨块 UTF-8 与 SSE 帧，区分连接超时、读取空闲、取消和服务错误。仅去掉完整外层围栏，用第一条非空行作 Subject，保留 Body 段落。
- 用 `src-tauri/tests/support/sse.rs` 和 `10d-ai-stream-replay.json` 覆盖拆帧、迟到事件、取消重试、失败保稿及脱敏，禁用真实凭据和私有内容。
