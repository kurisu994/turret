// Clone 流式帧与终态归约纯函数模块：负责校验单调 seq / operationId 并将流帧、终态响应或异常归约为确定状态转换
import type { CommandError } from '$lib/ipc';
import {
  isCloneStreamFrame,
  type CloneCleanupStatus,
  type ClonePhase,
  type CloneRepoResponse,
} from '$lib/ipc_m11';
import { formatCloneError, redactCloneText } from './CloneDialog.logic';

/** 流式帧归约后的确定状态转移指令 */
export type CloneStreamReduction =
  | { kind: 'ignore' }
  | {
      kind: 'progress';
      seq: number;
      phase: ClonePhase;
      percent: number | null;
      received: number | null;
      total: number | null;
      progressMessage: string | null;
    }
  | {
      kind: 'terminal';
      seq: number;
      status: 'completed' | 'failed' | 'cancelled';
      phase?: ClonePhase;
      percent?: number | null;
      cleanupStatus: CloneCleanupStatus | null;
      retainedTempPath: string | null;
      errorMessage?: string | null;
      progressMessage?: string | null;
      clonedPayload?: { repoId: string; worktreePath: string };
    };

/** 终态响应或异常归约后的确定状态转移指令 */
export interface CloneTerminalSettlement {
  status: 'completed' | 'failed' | 'cancelled';
  phase?: ClonePhase;
  percent?: number | null;
  cleanupStatus: CloneCleanupStatus | null;
  retainedTempPath: string | null;
  errorMessage?: string | null;
  progressMessage?: string | null;
  returnToForm?: boolean;
  clonedPayload?: { repoId: string; worktreePath: string };
}

/**
 * 校验并归约原始流式克隆帧：
 * - 拒绝不符合冻结契约（isCloneStreamFrame）、不匹配 operationId 或 seq 非严格递增的帧；
 * - 对进度消息统一执行凭据脱敏，绝不透传明文令牌或口令。
 */
export function reduceCloneStreamFrame(
  expectedOperationId: string,
  lastAppliedSeq: number,
  rawFrame: unknown,
): CloneStreamReduction {
  if (!isCloneStreamFrame(rawFrame)) {
    return { kind: 'ignore' };
  }
  if (rawFrame.operationId !== expectedOperationId) {
    return { kind: 'ignore' };
  }
  if (rawFrame.seq <= lastAppliedSeq) {
    return { kind: 'ignore' };
  }

  switch (rawFrame.kind) {
    case 'progress':
      return {
        kind: 'progress',
        seq: rawFrame.seq,
        phase: rawFrame.phase,
        percent: rawFrame.percent,
        received: rawFrame.received,
        total: rawFrame.total,
        progressMessage:
          rawFrame.message !== null ? redactCloneText(rawFrame.message) : null,
      };
    case 'completed':
      return {
        kind: 'terminal',
        seq: rawFrame.seq,
        status: 'completed',
        phase: 'Delivering',
        percent: 100,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
        errorMessage: null,
        progressMessage: '克隆完成，正在打开仓库…',
        clonedPayload: {
          repoId: rawFrame.repoId,
          worktreePath: rawFrame.worktreePath,
        },
      };
    case 'failed':
      return {
        kind: 'terminal',
        seq: rawFrame.seq,
        status: 'failed',
        cleanupStatus: rawFrame.cleanupStatus,
        retainedTempPath: rawFrame.retainedTempPath,
        errorMessage: formatCloneError(rawFrame.error),
        progressMessage: null,
      };
    case 'cancelled':
      return {
        kind: 'terminal',
        seq: rawFrame.seq,
        status: 'cancelled',
        phase: 'CleaningUp',
        cleanupStatus: rawFrame.cleanupStatus,
        retainedTempPath: rawFrame.retainedTempPath,
        progressMessage: '克隆已取消。',
      };
  }
}

/** 将 repoClone 终态响应归约为状态结算（仅在尚未通过流帧落定终态时执行） */
export function reduceCloneResponseTerminal(
  response: CloneRepoResponse,
  existingErrorMessage: string | null,
): CloneTerminalSettlement {
  if (response.terminalKind === 'completed') {
    if (
      response.repoId !== null &&
      response.repoId.trim().length > 0 &&
      response.worktreePath !== null &&
      response.worktreePath.trim().length > 0
    ) {
      return {
        status: 'completed',
        phase: 'Delivering',
        percent: 100,
        cleanupStatus: response.cleanupStatus,
        retainedTempPath: response.retainedTempPath,
        errorMessage: null,
        progressMessage: '克隆完成，正在打开仓库…',
        clonedPayload: {
          repoId: response.repoId,
          worktreePath: response.worktreePath,
        },
      };
    }
    return {
      status: 'failed',
      cleanupStatus: response.cleanupStatus,
      retainedTempPath: response.retainedTempPath,
      errorMessage:
        '[Internal] 克隆响应缺少有效的仓库标识或工作区路径，已中止打开。',
    };
  }

  if (response.terminalKind === 'cancelled') {
    return {
      status: 'cancelled',
      phase: 'CleaningUp',
      cleanupStatus: response.cleanupStatus,
      retainedTempPath: response.retainedTempPath,
      progressMessage: '克隆已取消。',
    };
  }

  return {
    status: 'failed',
    cleanupStatus: response.cleanupStatus,
    retainedTempPath: response.retainedTempPath,
    errorMessage:
      existingErrorMessage ??
      '克隆失败，请检查远程地址、认证配置或目标目录后重试。',
    progressMessage: null,
  };
}

/** 将克隆命令抛出的已脱敏 CommandError 归约为终态结算（入口前置拒绝直接回退表单） */
export function reduceCloneRejectedError(
  sanitizedError: CommandError,
  lastAppliedSeq: number,
  currentCleanupStatus: CloneCleanupStatus | null,
  currentRetainedTempPath: string | null,
): CloneTerminalSettlement {
  if (sanitizedError.code === 'Cancelled') {
    return {
      status: 'cancelled',
      phase: 'CleaningUp',
      cleanupStatus: currentCleanupStatus ?? 'NotNeeded',
      retainedTempPath: currentRetainedTempPath,
      progressMessage: '克隆已取消。',
    };
  }
  return {
    status: 'failed',
    cleanupStatus: currentCleanupStatus,
    retainedTempPath: currentRetainedTempPath,
    errorMessage: formatCloneError(sanitizedError),
    progressMessage: null,
    // 若在收到任何流式进度与清理结果前即被入口拒绝（如已有目录），直接回到表单便于修改路径重试
    returnToForm: lastAppliedSeq === 0 && currentCleanupStatus === null,
  };
}
