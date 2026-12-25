import {
  MAX_INVOCATION_TOKENS,
  type ToolbarActionSource,
  type ToolbarDispatchMeta,
} from './Toolbar.types';

/** 工具栏动作执行防重与在途互斥守卫接口 */
export interface ToolbarExecutionGuard {
  buildInvocationToken(actionId: string, meta?: ToolbarDispatchMeta): string | null;
  recordInvocationToken(token: string): void;
  isDuplicate(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
  ): 'in_flight' | 'deduplicated' | null;
  markStarted(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
    source: ToolbarActionSource,
  ): void;
  markFinished(actionId: string): void;
  isInFlight(actionId: string): boolean;
  getInFlightActionIds(): string[];
  beginHandoff(actionId: string): symbol;
  consumeHandoff(actionId: string): boolean;
  endHandoff(actionId: string, token: symbol): void;
  clearActiveLocks(): void;
}

/**
 * 创建工具栏防双触发与在途互斥守卫：
 * - 通过 invocationId / eventKey FIFO 队列提供跨入口幂等去重；
 * - 通过短时间窗拦截同帧键盘快捷键与原生菜单事件重复触发；
 * - 通过一次性同步交接令牌允许本控制器委托 actionsStore.dispatchAction 时不被包装器自拦截，
 *   但绝不覆盖异步 await 周期，防止并发外部调用绕过 in-flight 互斥锁。
 */
export function createToolbarExecutionGuard(options: {
  dedupWindowMs: number;
  maxInvocationTokens?: number;
}): ToolbarExecutionGuard {
  const dedupWindowMs = Math.max(0, options.dedupWindowMs);
  const maxTokens = options.maxInvocationTokens ?? MAX_INVOCATION_TOKENS;

  const inFlightActions = new Set<string>();
  const pendingControllerHandoff = new Map<string, symbol>();
  const recentExecutions = new Map<
    string,
    { atMs: number; source: ToolbarActionSource }
  >();
  const seenInvocationTokens = new Set<string>();
  const invocationTokenQueue: string[] = [];

  function buildInvocationToken(
    actionId: string,
    meta?: ToolbarDispatchMeta,
  ): string | null {
    if (meta?.invocationId && meta.invocationId.trim().length > 0) {
      return `inv:${actionId}:${meta.invocationId.trim()}`;
    }
    if (meta?.eventKey && meta.eventKey.trim().length > 0) {
      return `evt:${actionId}:${meta.eventKey.trim()}`;
    }
    return null;
  }

  function recordInvocationToken(token: string): void {
    if (seenInvocationTokens.has(token)) {
      return;
    }
    seenInvocationTokens.add(token);
    invocationTokenQueue.push(token);
    while (invocationTokenQueue.length > maxTokens) {
      const evicted = invocationTokenQueue.shift();
      if (evicted !== undefined) {
        seenInvocationTokens.delete(evicted);
      }
    }
  }

  function isDuplicate(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
  ): 'in_flight' | 'deduplicated' | null {
    if (inFlightActions.has(actionId)) {
      return 'in_flight';
    }
    if (invocationToken !== null && seenInvocationTokens.has(invocationToken)) {
      return 'deduplicated';
    }
    if (dedupWindowMs > 0) {
      const recent = recentExecutions.get(actionId);
      if (
        recent !== undefined &&
        timestampMs - recent.atMs >= 0 &&
        timestampMs - recent.atMs <= dedupWindowMs
      ) {
        return 'deduplicated';
      }
    }
    return null;
  }

  function markStarted(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
    source: ToolbarActionSource,
  ): void {
    if (invocationToken !== null) {
      recordInvocationToken(invocationToken);
    }
    inFlightActions.add(actionId);
    recentExecutions.set(actionId, { atMs: timestampMs, source });
  }

  function markFinished(actionId: string): void {
    inFlightActions.delete(actionId);
  }

  function beginHandoff(actionId: string): symbol {
    const token = Symbol(`toolbar-handoff:${actionId}`);
    pendingControllerHandoff.set(actionId, token);
    return token;
  }

  function consumeHandoff(actionId: string): boolean {
    if (!pendingControllerHandoff.has(actionId)) {
      return false;
    }
    // 同步入口立刻消费一次性豁免令牌，不再覆盖整个 await 周期
    pendingControllerHandoff.delete(actionId);
    return true;
  }

  function endHandoff(actionId: string, token: symbol): void {
    if (pendingControllerHandoff.get(actionId) === token) {
      pendingControllerHandoff.delete(actionId);
    }
  }

  function clearActiveLocks(): void {
    inFlightActions.clear();
    pendingControllerHandoff.clear();
  }

  return {
    buildInvocationToken,
    recordInvocationToken,
    isDuplicate,
    markStarted,
    markFinished,
    isInFlight(actionId: string): boolean {
      return inFlightActions.has(actionId);
    },
    getInFlightActionIds(): string[] {
      return [...inFlightActions];
    },
    beginHandoff,
    consumeHandoff,
    endHandoff,
    clearActiveLocks,
  };
}
