/* global process */
/**
 * memory-bank 路径触发注入 —— OpenCode 插件
 *
 * OpenCode 的工具钩子无法给「当前这一轮」补上下文，所以这里沿用 Trellis 的做法：
 * 命中规范时抛出一个模型可见的错误，把规范内容随错误消息带出去；Python 侧已经
 * 记录了这次注入，模型重试同一次调用时就不会再被拦下，操作正常执行。
 *
 * 真正的匹配逻辑全在 .opencode/hooks/inject-memory-bank.py 里，本文件只做适配。
 */

import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";

const PYTHON = process.platform === "win32" ? "python" : "python3";
const HOOK_REL = [".opencode", "hooks", "inject-memory-bank.py"];

function runHook(directory, payload) {
  const hookPath = join(directory, ...HOOK_REL);
  if (!existsSync(hookPath)) return null;
  try {
    const stdout = execFileSync(PYTHON, [hookPath], {
      cwd: directory,
      encoding: "utf-8",
      input: JSON.stringify(payload),
      stdio: ["pipe", "pipe", "pipe"],
      timeout: 15000,
    });
    if (!stdout.trim()) return null;
    return JSON.parse(stdout)?.hookSpecificOutput ?? null;
  } catch {
    return null; // 注入失败绝不打断用户的正常操作
  }
}

/** 把 OpenCode 的工具调用整形成 hook 认识的 payload。 */
function buildPayload(directory, input, output) {
  const tool = input?.tool?.toLowerCase();
  const args = output?.args;
  if (!args) return null;

  const base = {
    hook_event_name: "PreToolUse",
    session_id: input?.sessionID,
    cwd: directory,
  };

  if (tool === "edit" || tool === "write") {
    if (typeof args.filePath !== "string" || !args.filePath.trim()) return null;
    return {
      ...base,
      tool_name: tool === "edit" ? "Edit" : "Write",
      tool_input: { file_path: args.filePath },
    };
  }

  if (tool === "apply_patch") {
    if (typeof args.patchText !== "string" || !args.patchText.trim()) return null;
    return { ...base, tool_name: "apply_patch", tool_input: { command: args.patchText } };
  }

  return null;
}

const disabled = () =>
  process.env.MEMORY_BANK_HOOKS === "0" || process.env.MEMORY_BANK_DISABLE_HOOKS === "1";

export default async ({ directory }) => ({
  // 上下文被压缩后，已注入的规范也随之消失，清空记录让它们能重新注入
  event: async ({ event }) => {
    if (disabled()) return;
    if (event?.type !== "session.compacted" || !event?.properties?.sessionID) return;
    runHook(directory, {
      hook_event_name: "SessionStart",
      session_id: event.properties.sessionID,
      source: "compact",
      cwd: directory,
    });
  },

  "tool.execute.before": async (input, output) => {
    if (disabled()) return;
    const payload = buildPayload(directory, input, output);
    if (!payload) return;

    const result = runHook(directory, payload);
    const context = result?.additionalContext;
    if (result?.permissionDecision !== "deny" || typeof context !== "string") return;

    throw new Error(
      "已加载与本次改动相关的项目规范，请阅读后重试同一次调用。\n\n" + context,
    );
  },
});
