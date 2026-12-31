// 基于 Svelte 5 Runes 的版本化仓库状态 Store（含严格 ping 校验、单调版本守卫、回切恢复与活跃 Diff 请求防护）

import {
  appBootstrap,
  getIpcTransportAdapter,
  getWindowBoundRepoSnapshot,
  isCommandError,
  isTauriRuntime,
  normalizeCommandError,
  ping,
  type AppBootstrapResponse,
  type CommandError,
  type DiffBasis,
  type DiffRequest,
  type DiffResponse,
  type PingResponse,
  type RepoSnapshot,
} from '$lib/ipc';

interface RepoVersionWatermark {
  stateVersion: number;
  indexVersion: number;
}

export interface ActiveDiffRequest {
  requestId: string;
  generation: number;
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  ignoreWhitespace: boolean;
  stateVersion: number;
  indexVersion: number;
  hunkId?: string | null;
  hunkIndex?: number | null;
  chunkIndex?: number | null;
}

export interface ApplySnapshotOptions {
  generation: number;
  reloadToken?: string;
}

export interface ApplyDiffOptions {
  generation: number;
  requestId?: string;
}

/** 仓库级错误来源归属，用于同类操作重试成功后精准清理旧错误横幅而不误清其他并发/跨仓错误 */
export interface RepoErrorAttribution {
  repoId: string | null;
  source: string;
  /** 前端生成的独立操作标识，用于区分不同同步/写操作产生的错误 */
  operationId?: string | null;
  /** 前端生成的独立错误实例令牌，用于区分同 code+message 且无后端 operationId 的不同错误 */
  errorToken?: string | null;
  /** 未经 Svelte $state Proxy 包装的原始错误对象引用，用于无令牌场景的严格对象引用身份核验 */
  rawError?: CommandError | null;
}

/** 冷启动引导状态：严格区分「尚未完成（idle/loading）」与「已完成（ready，含旧版本缺省 isolatedMode 字段）」 */
export type AppBootstrapStatus = 'idle' | 'loading' | 'ready' | 'failed' | 'fallback';

/** 创建响应式仓库状态 Store 实例 */
export function createRepoStore() {
  let activeRepoId = $state<string | null>(null);
  let snapshot = $state<RepoSnapshot | null>(null);
  let diff = $state<DiffResponse | null>(null);
  let bootstrap = $state<AppBootstrapResponse | null>(null);
  let bootstrapStatus = $state<AppBootstrapStatus>('idle');
  let pingResponse = $state<PingResponse | null>(null);
  let lastError = $state<CommandError | null>(null);
  let isBusy = $state<boolean>(false);
  let isNonTauriFallback = $state<boolean>(false);
  let selectionGeneration = $state<number>(1);
  /** 同仓同会话已由 applySnapshot 真实接纳的快照单调统计计数（仅作普通快照接纳观测，不参与工作副本恢复锁解锁裁决，R4-P1-02） */
  let acceptedSnapshotSeq = $state<number>(0);
  let bootstrapSeq = 0;

  // 按 repoId 独立记录最高已知版本水位与最新快照缓存，支持切仓后安全回切
  const repoWatermarks = new Map<string, RepoVersionWatermark>();
  const repoSnapshots = new Map<string, RepoSnapshot>();

  let activeDiffRequest: ActiveDiffRequest | null = null;
  let lastErrorAttribution: RepoErrorAttribution | null = null;
  let pendingReloadToken: string | null = null;
  let pendingReloadRepoId: string | null = null;
  let tokenCounter = 0;

  const hasRepo = $derived<boolean>(activeRepoId !== null);
  const stateVersion = $derived<number>(snapshot?.stateVersion ?? 0);
  const indexVersion = $derived<number>(snapshot?.indexVersion ?? 0);
  const hasActiveOperation = $derived<boolean>(
    snapshot !== null && snapshot.operationKind !== 'None',
  );
  const hasStagedChanges = $derived<boolean>(
    snapshot?.allowedActions.hasStagedChanges ?? false,
  );

  /** 为指定仓库签发一次性回切/重读令牌（仍严禁任何版本倒退） */
  function issueReloadToken(repoId: string): string {
    tokenCounter += 1;
    const token = `reload-${repoId}-${selectionGeneration}-${tokenCounter}`;
    pendingReloadToken = token;
    pendingReloadRepoId = repoId;
    return token;
  }

  /** 应用新的仓库快照；强制校验必传代数、已选仓库归属、单调严格递增 stateVersion 与一次性重载令牌 */
  function applySnapshot(
    next: RepoSnapshot,
    options: ApplySnapshotOptions,
  ): boolean {
    if (
      options === null ||
      options === undefined ||
      typeof options !== 'object' ||
      typeof options.generation !== 'number' ||
      !Number.isSafeInteger(options.generation) ||
      options.generation !== selectionGeneration
    ) {
      return false;
    }

    if (activeRepoId === null || next.repoId !== activeRepoId) {
      return false;
    }

    const prev = repoWatermarks.get(next.repoId);
    if (prev !== undefined) {
      // 严禁 (1,1) -> (1,2)：同仓无有效 reloadToken 时 stateVersion 必须严格递增且 indexVersion 不回退
      const isMonotonicAdvance =
        next.stateVersion > prev.stateVersion &&
        next.indexVersion >= prev.indexVersion;

      const isAuthorizedReload =
        typeof options.reloadToken === 'string' &&
        options.reloadToken.length > 0 &&
        pendingReloadToken !== null &&
        options.reloadToken === pendingReloadToken &&
        pendingReloadRepoId === next.repoId &&
        next.stateVersion === prev.stateVersion &&
        next.indexVersion === prev.indexVersion;

      if (!isMonotonicAdvance && !isAuthorizedReload) {
        return false;
      }
    }

    // 无论是版本推进还是令牌消费，一旦接受新快照立即作废当前一次性 reloadToken
    pendingReloadToken = null;
    pendingReloadRepoId = null;

    activeRepoId = next.repoId;
    snapshot = next;
    acceptedSnapshotSeq += 1;
    repoWatermarks.set(next.repoId, {
      stateVersion: next.stateVersion,
      indexVersion: next.indexVersion,
    });
    repoSnapshots.set(next.repoId, next);

    if (
      diff !== null &&
      (diff.repoId !== next.repoId ||
        diff.stateVersion !== next.stateVersion ||
        diff.indexVersion !== next.indexVersion)
    ) {
      diff = null;
    }

    if (
      activeDiffRequest !== null &&
      (activeDiffRequest.repoId !== next.repoId ||
        activeDiffRequest.stateVersion !== next.stateVersion ||
        activeDiffRequest.indexVersion !== next.indexVersion)
    ) {
      activeDiffRequest = null;
    }

    return true;
  }

  /** 注册当前活跃 Diff 请求身份，用于拦截同版本乱序、未来版本及切仓/关仓后的迟到回调 */
  function beginDiffRequest(
    request: Omit<DiffRequest, 'requestId'> & {
      requestId: string;
      hunkId?: string | null;
    },
  ): ActiveDiffRequest {
    const active: ActiveDiffRequest = {
      requestId: request.requestId,
      generation: selectionGeneration,
      repoId: request.repoId,
      repoPath: request.repoPath,
      basis: request.basis,
      ignoreWhitespace: request.ignoreWhitespace,
      stateVersion: request.stateVersion,
      indexVersion: request.indexVersion,
      hunkId: request.hunkId ?? null,
      hunkIndex: request.hunkIndex ?? null,
      chunkIndex: request.chunkIndex ?? null,
    };
    activeDiffRequest = active;
    return active;
  }

  /** 应用新的 Diff 响应；强制校验必传代数、当前仓库、精确快照版本、完整请求参数与响应自身 requestId */
  function applyDiffResponse(
    next: DiffResponse,
    options: ApplyDiffOptions,
  ): boolean {
    if (
      options === null ||
      options === undefined ||
      typeof options !== 'object' ||
      typeof options.generation !== 'number' ||
      !Number.isSafeInteger(options.generation) ||
      options.generation !== selectionGeneration
    ) {
      return false;
    }

    if (activeRepoId === null || snapshot === null || next.repoId !== activeRepoId) {
      return false;
    }

    // 既拒绝旧版本，也拒绝尚未收到对应 RepoSnapshot 的未来版本响应
    if (
      next.stateVersion !== snapshot.stateVersion ||
      next.indexVersion !== snapshot.indexVersion
    ) {
      return false;
    }

    if (activeDiffRequest === null) {
      return false;
    }

    if (
      activeDiffRequest.generation !== selectionGeneration ||
      activeDiffRequest.repoId !== next.repoId ||
      activeDiffRequest.repoPath !== next.repoPath ||
      activeDiffRequest.basis !== next.basis ||
      activeDiffRequest.ignoreWhitespace !== next.ignoreWhitespace ||
      activeDiffRequest.stateVersion !== next.stateVersion ||
      activeDiffRequest.indexVersion !== next.indexVersion
    ) {
      return false;
    }

    // 严禁用 options.requestId 覆盖响应自身错误/缺失的 requestId
    if (
      typeof next.requestId !== 'string' ||
      next.requestId.length === 0 ||
      next.requestId !== activeDiffRequest.requestId
    ) {
      return false;
    }

    if (
      options.requestId !== undefined &&
      options.requestId !== activeDiffRequest.requestId
    ) {
      return false;
    }

    const expectedChunk = activeDiffRequest.chunkIndex ?? 0;
    if (next.chunkIndex !== expectedChunk) {
      return false;
    }

    if (
      activeDiffRequest.hunkId !== null &&
      activeDiffRequest.hunkId !== undefined
    ) {
      const expectedHunkId = activeDiffRequest.hunkId;
      if (
        next.lines.length === 0 ||
        next.chunks.length === 0 ||
        !next.lines.every((line) => line.hunkId === expectedHunkId) ||
        !next.chunks.every((chunk) => chunk.hunkId === expectedHunkId)
      ) {
        return false;
      }
    }

    if (
      activeDiffRequest.hunkIndex !== null &&
      activeDiffRequest.hunkIndex !== undefined
    ) {
      const expectedHunkIndex = activeDiffRequest.hunkIndex;
      if (
        next.chunks.length > 0 &&
        !next.chunks.every((chunk) => chunk.hunkIndex === expectedHunkIndex)
      ) {
        return false;
      }
    }

    diff = next;
    return true;
  }

  /** 切换当前聚焦仓库或关闭当前仓库（null），递增代数并使所有在途快照与 Diff 响应立即失效 */
  function selectRepo(repoId: string | null): number {
    if (repoId !== null && repoId === activeRepoId) {
      return selectionGeneration;
    }

    selectionGeneration += 1;
    acceptedSnapshotSeq = 0;
    activeDiffRequest = null;
    pendingReloadToken = null;
    pendingReloadRepoId = null;
    diff = null;
    lastError = null;
    lastErrorAttribution = null;

    if (repoId === null) {
      activeRepoId = null;
      snapshot = null;
      return selectionGeneration;
    }

    activeRepoId = repoId;
    snapshot = repoSnapshots.get(repoId) ?? null;
    return selectionGeneration;
  }

  /** 关闭当前仓库 */
  function closeRepo(): number {
    return selectRepo(null);
  }

  function setBusy(busy: boolean): void {
    isBusy = busy;
  }

  function setError(
    error: CommandError | null,
    attribution?: RepoErrorAttribution | null,
  ): void {
    lastError = error;
    lastErrorAttribution =
      error === null
        ? null
        : {
            ...(attribution ?? { repoId: activeRepoId, source: 'unknown' }),
            rawError: error,
          };
  }

  /** 仅当当前错误归属指定仓库且来源于同一操作类别时才清除，避免误清其他并发操作或跨仓错误 */
  function clearErrorForSource(repoId: string, source: string): boolean {
    if (
      lastError === null ||
      activeRepoId !== repoId ||
      lastErrorAttribution === null ||
      lastErrorAttribution.repoId !== repoId ||
      lastErrorAttribution.source !== source
    ) {
      return false;
    }
    lastError = null;
    lastErrorAttribution = null;
    return true;
  }

  /** 冷启动探测 IPC 连通性并严格校验 ping nonce/pong，不匹配时拒绝继续引导 */
  async function bootstrapApp(): Promise<AppBootstrapResponse | null> {
    const seq = ++bootstrapSeq;
    if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
      isNonTauriFallback = true;
      bootstrap = null;
      bootstrapStatus = 'fallback';
      lastError = null;
      return null;
    }

    isNonTauriFallback = false;
    bootstrap = null;
    bootstrapStatus = 'loading';
    isBusy = true;
    lastError = null;
    try {
      const sentNonce = `bootstrap-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      const res = await ping({ nonce: sentNonce });
      if (seq !== bootstrapSeq) {
        return null;
      }
      if (res.nonce !== sentNonce || res.pong !== 'pong') {
        pingResponse = null;
        bootstrap = null;
        bootstrapStatus = 'failed';
        lastError = {
          code: 'InvalidInput',
          message: `IPC ping handshake verification failed (expected pong="pong" & nonce="${sentNonce}", received pong="${String(res.pong)}" & nonce="${String(res.nonce)}")`,
          retryable: false,
          details: {
            expectedNonce: sentNonce,
            actualNonce: res.nonce,
            expectedPong: 'pong',
            actualPong: res.pong,
          },
        };
        return null;
      }

      pingResponse = res;
      const info = await appBootstrap();
      if (seq !== bootstrapSeq) {
        return null;
      }
      bootstrap = info;
      bootstrapStatus = 'ready';
      return info;
    } catch (err) {
      if (seq !== bootstrapSeq) {
        return null;
      }
      bootstrap = null;
      bootstrapStatus = 'failed';
      lastError = normalizeCommandError(err);
      return null;
    } finally {
      if (seq === bootstrapSeq) {
        isBusy = false;
      }
    }
  }

  /**
   * 新窗口启动时按调用方窗口标签拉取后端已绑定的仓库初始快照（11A P1-04）：
   * - 不修改 `bootstrapApp()` 契约，保证 10P 冷启动单测零回归；
   * - 若期间用户已手动切仓或重置状态（`activeRepoId !== null` 或 `selectionGeneration` 变化），自动丢弃在途引导快照；
   * - 若当前窗口无绑定仓库（返回 `null`），优雅保持空仓态不报错。
   */
  async function loadBoundRepoForWindow(
    windowLabel?: string | null,
  ): Promise<RepoSnapshot | null> {
    if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
      return null;
    }
    if (activeRepoId !== null) {
      return null;
    }

    const generationBeforeQuery = selectionGeneration;
    try {
      const bound = await getWindowBoundRepoSnapshot(windowLabel);
      if (bound === null) {
        return null;
      }
      if (activeRepoId !== null || selectionGeneration !== generationBeforeQuery) {
        return null;
      }

      const nextGen = selectRepo(bound.repoId);
      const applied = applySnapshot(bound.snapshot, { generation: nextGen });
      return applied ? bound.snapshot : null;
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (isCommandError(err) && normalized.code !== 'NotImplemented') {
        lastError = normalized;
      }
      return null;
    }
  }

  /** 重置仓库状态与全部在途请求代数（不清理应用级 bootstrap 元数据） */
  function reset(): void {
    selectionGeneration += 1;
    acceptedSnapshotSeq = 0;
    activeRepoId = null;
    snapshot = null;
    diff = null;
    lastError = null;
    lastErrorAttribution = null;
    isBusy = false;
    activeDiffRequest = null;
    pendingReloadToken = null;
    pendingReloadRepoId = null;
    repoWatermarks.clear();
    repoSnapshots.clear();
  }

  return {
    get activeRepoId() {
      return activeRepoId;
    },
    get snapshot() {
      return snapshot;
    },
    get diff() {
      return diff;
    },
    get bootstrap() {
      return bootstrap;
    },
    get bootstrapStatus() {
      return bootstrapStatus;
    },
    get pingResponse() {
      return pingResponse;
    },
    get lastError() {
      return lastError;
    },
    get lastErrorAttribution() {
      return lastErrorAttribution;
    },
    get isBusy() {
      return isBusy;
    },
    get isNonTauriFallback() {
      return isNonTauriFallback;
    },
    get hasRepo() {
      return hasRepo;
    },
    get stateVersion() {
      return stateVersion;
    },
    get indexVersion() {
      return indexVersion;
    },
    get hasActiveOperation() {
      return hasActiveOperation;
    },
    get hasStagedChanges() {
      return hasStagedChanges;
    },
    get selectionGeneration() {
      return selectionGeneration;
    },
    get acceptedSnapshotSeq() {
      return acceptedSnapshotSeq;
    },
    get activeDiffRequest() {
      return activeDiffRequest;
    },
    issueReloadToken,
    applySnapshot,
    beginDiffRequest,
    applyDiffResponse,
    selectRepo,
    closeRepo,
    setBusy,
    setError,
    clearErrorForSource,
    bootstrapApp,
    loadBoundRepoForWindow,
    reset,
  };
}

export type RepoStore = ReturnType<typeof createRepoStore>;

/** 全局仓库状态 Store 单例 */
export const repoStore: RepoStore = createRepoStore();
