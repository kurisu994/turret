import {
  MAX_INVOCATION_TOKENS,
  type ToolbarActionSource,
  type ToolbarDispatchMeta,
} from './Toolbar.types';

/** 未绑定具体仓库（或全局动作）时的工具栏防重作用域常量 */
export const GLOBAL_TOOLBAR_SCOPE = '__global__';

/** 将可选仓库 ID 规范化为工具栏执行守卫作用域键（空值归入全局作用域，非空值隔离至对应仓库） */
export function normalizeToolbarScopeKey(scopeKey?: string | null): string {
  if (typeof scopeKey === 'string') {
    const trimmed = scopeKey.trim();
    if (trimmed.length > 0) {
      return trimmed.startsWith('repo:') ? trimmed : `repo:${trimmed}`;
    }
  }
  return GLOBAL_TOOLBAR_SCOPE;
}

function makeScopedActionKey(normalizedScope: string, actionId: string): string {
  return `${normalizedScope}::${actionId}`;
}

/** 工具栏动作执行防重与在途互斥守卫接口（支持按仓库作用域隔离，同时兼容无作用域旧调用签名） */
export interface ToolbarExecutionGuard {
  buildInvocationToken(
    actionId: string,
    meta?: ToolbarDispatchMeta,
    scopeKey?: string | null,
  ): string | null;
  recordInvocationToken(token: string): void;
  isDuplicate(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
    scopeKey?: string | null,
  ): 'in_flight' | 'deduplicated' | null;
  markStarted(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
    source: ToolbarActionSource,
    scopeKey?: string | null,
  ): void;
  markFinished(actionId: string, scopeKey?: string | null): void;
  isInFlight(actionId: string, scopeKey?: string | null): boolean;
  /** 返回当前作用域可见的在途动作集合：传具体仓库时返回该仓与全局作用域并集，传 null 仅返回全局，省略时返回全部 */
  getInFlightActionIds(scopeKey?: string | null): string[];
  beginHandoff(actionId: string, scopeKey?: string | null): symbol;
  consumeHandoff(actionId: string, scopeKey?: string | null): boolean;
  endHandoff(actionId: string, token: symbol, scopeKey?: string | null): void;
  /** 清除指定动作在指定作用域的短窗去重记录（例如主动取消弹窗后允许立即重新打开，W1B-R1-P2-01） */
  clearRecentExecution(actionId: string, scopeKey?: string | null): void;
  clearActiveLocks(scopeKey?: string | null): void;
}

/**
 * 创建工具栏防双触发与在途互斥守卫：
 * - 按仓库作用域（repoId / scopeKey）隔离在途互斥、短时间窗去重、同步交接令牌与调用令牌，
 *   防止仓 A 在途同步操作拦截切仓后仓 B 的同一快捷键或工具栏动作（C-R1-P1-09）；
 * - 全局无仓动作（如 open_quickly / open_repo）归入 GLOBAL_TOOLBAR_SCOPE，保留全局防重语义；
 * - 通过一次性同步交接令牌允许本控制器委托 actionsStore.dispatchAction 时不被包装器自拦截，
 *   但绝不覆盖异步 await 周期，防止并发外部调用绕过 in-flight 互斥锁。
 */
export function createToolbarExecutionGuard(options: {
  dedupWindowMs: number;
  maxInvocationTokens?: number;
}): ToolbarExecutionGuard {
  const dedupWindowMs = Math.max(0, options.dedupWindowMs);
  const maxTokens = options.maxInvocationTokens ?? MAX_INVOCATION_TOKENS;

  const inFlightByScope = new Map<string, Set<string>>();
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
    scopeKey?: string | null,
  ): string | null {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    const scopeSegment =
      normalizedScope === GLOBAL_TOOLBAR_SCOPE ? '' : `${normalizedScope}:`;
    if (meta?.invocationId && meta.invocationId.trim().length > 0) {
      return `inv:${scopeSegment}${actionId}:${meta.invocationId.trim()}`;
    }
    if (meta?.eventKey && meta.eventKey.trim().length > 0) {
      return `evt:${scopeSegment}${actionId}:${meta.eventKey.trim()}`;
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
    scopeKey?: string | null,
  ): 'in_flight' | 'deduplicated' | null {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    if (inFlightByScope.get(normalizedScope)?.has(actionId) === true) {
      return 'in_flight';
    }
    if (invocationToken !== null && seenInvocationTokens.has(invocationToken)) {
      return 'deduplicated';
    }
    if (dedupWindowMs > 0) {
      const recent = recentExecutions.get(
        makeScopedActionKey(normalizedScope, actionId),
      );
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
    scopeKey?: string | null,
  ): void {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    if (invocationToken !== null) {
      recordInvocationToken(invocationToken);
    }
    let scopeSet = inFlightByScope.get(normalizedScope);
    if (scopeSet === undefined) {
      scopeSet = new Set<string>();
      inFlightByScope.set(normalizedScope, scopeSet);
    }
    scopeSet.add(actionId);
    recentExecutions.set(makeScopedActionKey(normalizedScope, actionId), {
      atMs: timestampMs,
      source,
    });
  }

  function markFinished(actionId: string, scopeKey?: string | null): void {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    const scopeSet = inFlightByScope.get(normalizedScope);
    if (scopeSet === undefined) {
      return;
    }
    scopeSet.delete(actionId);
    if (scopeSet.size === 0) {
      inFlightByScope.delete(normalizedScope);
    }
  }

  function beginHandoff(actionId: string, scopeKey?: string | null): symbol {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    const scopedKey = makeScopedActionKey(normalizedScope, actionId);
    const token = Symbol(`toolbar-handoff:${scopedKey}`);
    pendingControllerHandoff.set(scopedKey, token);
    return token;
  }

  function consumeHandoff(actionId: string, scopeKey?: string | null): boolean {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    const scopedKey = makeScopedActionKey(normalizedScope, actionId);
    if (!pendingControllerHandoff.has(scopedKey)) {
      return false;
    }
    // 同步入口立刻消费一次性豁免令牌，不再覆盖整个 await 周期
    pendingControllerHandoff.delete(scopedKey);
    return true;
  }

  function endHandoff(
    actionId: string,
    token: symbol,
    scopeKey?: string | null,
  ): void {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    const scopedKey = makeScopedActionKey(normalizedScope, actionId);
    if (pendingControllerHandoff.get(scopedKey) === token) {
      pendingControllerHandoff.delete(scopedKey);
    }
  }

  function clearRecentExecution(
    actionId: string,
    scopeKey?: string | null,
  ): void {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    recentExecutions.delete(makeScopedActionKey(normalizedScope, actionId));
  }

  function clearActiveLocks(scopeKey?: string | null): void {
    if (scopeKey === undefined) {
      inFlightByScope.clear();
      pendingControllerHandoff.clear();
      return;
    }
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    inFlightByScope.delete(normalizedScope);
    const prefix = `${normalizedScope}::`;
    for (const key of [...pendingControllerHandoff.keys()]) {
      if (key.startsWith(prefix)) {
        pendingControllerHandoff.delete(key);
      }
    }
  }

  function isInFlight(actionId: string, scopeKey?: string | null): boolean {
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    return inFlightByScope.get(normalizedScope)?.has(actionId) === true;
  }

  function getInFlightActionIds(scopeKey?: string | null): string[] {
    if (scopeKey === undefined) {
      const merged = new Set<string>();
      for (const scopeSet of inFlightByScope.values()) {
        for (const id of scopeSet) {
          merged.add(id);
        }
      }
      return [...merged];
    }
    const normalizedScope = normalizeToolbarScopeKey(scopeKey);
    const result = new Set<string>();
    const globalSet = inFlightByScope.get(GLOBAL_TOOLBAR_SCOPE);
    if (globalSet !== undefined) {
      for (const id of globalSet) {
        result.add(id);
      }
    }
    if (normalizedScope !== GLOBAL_TOOLBAR_SCOPE) {
      const repoSet = inFlightByScope.get(normalizedScope);
      if (repoSet !== undefined) {
        for (const id of repoSet) {
          result.add(id);
        }
      }
    }
    return [...result];
  }

  return {
    buildInvocationToken,
    recordInvocationToken,
    isDuplicate,
    markStarted,
    markFinished,
    isInFlight,
    getInFlightActionIds,
    beginHandoff,
    consumeHandoff,
    endHandoff,
    clearRecentExecution,
    clearActiveLocks,
  };
}
