// 主工具栏外置 Sync / Push 状态反馈控制器（Svelte 5 Runes）：
// 在 11C 模式下把进度、AuthWaiting、非快进拒推与错误条统一收口到主工具栏下方独立反馈区，
// 保持 1280px 主工具栏严格单行不挤压，同时完整支持 SSR 同步派生与客户端交互关闭/取消。
import { untrack } from 'svelte';
import { normalizeCommandError, type CommandError, type RepoSnapshot } from '$lib/ipc';
import type { NonFastForwardRefreshStatus } from '../../app/repo-operation-state.svelte';
import { redactCommandError } from './Activity.redact';
import {
  derivePushViewState,
  type PushDerivedViewState,
  type PushLocalFeedbackState,
  type PushNffBinding,
} from './Push.viewState';
import type {
  SyncFeedbackDismissContext,
  SyncLocalFeedbackState,
  SyncProgressState,
} from './Sync.types';
import {
  deriveSyncViewState,
  type SyncDerivedViewState,
} from './Sync.viewState';

/** 外置反馈状态控制器所需的响应式读取与回调依赖 */
export interface ToolbarDockedFeedbackDeps {
  getEnabled: () => boolean;
  getSnapshot: () => RepoSnapshot | null;
  getSelectionGeneration: () => number;
  getSyncState: () => SyncProgressState | null;
  getRejectedNonFastForward: () => boolean;
  getNonFastForwardDetail: () => string | null;
  getNonFastForwardRefreshFailed?: () => boolean;
  getNonFastForwardRefreshError?: () => string | null;
  getNonFastForwardRefreshStatus?: () => NonFastForwardRefreshStatus | undefined;
  getOnCancelSync: () =>
    | ((operationId: string | null) => void | boolean | Promise<void | boolean>)
    | undefined;
  getOnDismissSyncError: () =>
    | ((context?: SyncFeedbackDismissContext) => void)
    | undefined;
}

function createEmptySyncLocalFeedback(
  repoId: string | null,
  selectionGeneration: number,
): SyncLocalFeedbackState {
  return {
    repoId,
    selectionGeneration,
    operationToken: null,
    pendingKind: null,
    localCancelling: false,
    localError: null,
    localErrorOperationId: null,
    localErrorToken: null,
  };
}

function createEmptyPushLocalFeedback(
  repoId: string | null,
  selectionGeneration: number,
): PushLocalFeedbackState {
  return {
    repoId,
    selectionGeneration,
    operationToken: null,
    pendingPush: false,
    localCancelling: false,
    localError: null,
    localErrorOperationId: null,
    localErrorToken: null,
    localNonFastForwardRecord: null,
  };
}

/** 创建主工具栏外置同步/推送反馈协调状态对象 */
export function createToolbarDockedFeedbackState(
  deps: ToolbarDockedFeedbackDeps,
) {
  let localSyncFeedback = $state<SyncLocalFeedbackState>(
    createEmptySyncLocalFeedback(
      untrack(() => deps.getSnapshot()?.repoId ?? null),
      untrack(() => deps.getSelectionGeneration()),
    ),
  );
  let localPushFeedback = $state<PushLocalFeedbackState>(
    createEmptyPushLocalFeedback(
      untrack(() => deps.getSnapshot()?.repoId ?? null),
      untrack(() => deps.getSelectionGeneration()),
    ),
  );
  let dismissedExternalSyncErrorRef = $state<CommandError | null>(null);
  let dismissedExternalSyncErrorToken = $state<string | null>(null);
  let dismissedExternalPushErrorRef = $state<CommandError | null>(null);
  let dismissedExternalPushErrorToken = $state<string | null>(null);
  let dismissedExternalNff = $state<boolean>(false);

  // 作用域版本号与当前活跃操作令牌：切仓、切代次（含 A→B→A）或新操作启动后拒绝一切旧异步回写与迟到取消结果
  let scopeRevision = $state<number>(0);
  let cancelErrSeq = 0;
  let activeSyncOpToken: string | null = null;
  let activePushOpToken: string | null = null;
  let lastObservedScope: { repoId: string | null; generation: number } | null = null;

  function getCurrentRepoId(): string | null {
    return deps.getSnapshot()?.repoId ?? null;
  }

  function getCurrentGeneration(): number {
    return deps.getSelectionGeneration();
  }

  function isCurrentActiveScope(
    repoId: string | null,
    generation: number,
  ): boolean {
    const activeRepoId = getCurrentRepoId();
    return (
      activeRepoId !== null &&
      repoId === activeRepoId &&
      generation === getCurrentGeneration()
    );
  }

  const currentNffBinding = $derived.by<PushNffBinding>(() => {
    const snap = deps.getSnapshot();
    return {
      repoId: snap?.repoId ?? null,
      branchName: snap !== null && snap.headKind === 'Normal' ? snap.headBranch : null,
      headOid: snap?.headOid ?? null,
    };
  });

  // 过滤不属于当前活跃仓库或旧选择代次的外部同步状态：
  // 无论旧代次是否仍处于 active 运行态，A→B→A 回切后均直接返回 null，严禁暴露旧代次进度、取消按钮或错误
  const scopedExternalSyncState = $derived.by<SyncProgressState | null>(() => {
    void scopeRevision;
    const ext = deps.getSyncState();
    if (ext === null) {
      return null;
    }
    const activeRepoId = deps.getSnapshot()?.repoId ?? null;
    if (ext.repoId !== null && ext.repoId !== activeRepoId) {
      return null;
    }
    const currentGen = deps.getSelectionGeneration();
    if (
      typeof ext.selectionGeneration === 'number' &&
      ext.selectionGeneration !== currentGen
    ) {
      return null;
    }
    return ext;
  });

  // 派生层双重隔离：即便切仓当帧 $effect 尚未执行 resetOnRepoSwitch，旧仓/旧代次的本地反馈也绝不被渲染
  const scopedLocalSyncFeedback = $derived.by<SyncLocalFeedbackState>(() => {
    void scopeRevision;
    const activeRepoId = deps.getSnapshot()?.repoId ?? null;
    const currentGen = deps.getSelectionGeneration();
    if (
      activeRepoId === null ||
      localSyncFeedback.repoId !== activeRepoId ||
      localSyncFeedback.selectionGeneration !== currentGen
    ) {
      return createEmptySyncLocalFeedback(activeRepoId, currentGen);
    }
    return localSyncFeedback;
  });

  const scopedLocalPushFeedback = $derived.by<PushLocalFeedbackState>(() => {
    void scopeRevision;
    const activeRepoId = deps.getSnapshot()?.repoId ?? null;
    const currentGen = deps.getSelectionGeneration();
    if (
      activeRepoId === null ||
      localPushFeedback.repoId !== activeRepoId ||
      localPushFeedback.selectionGeneration !== currentGen
    ) {
      return createEmptyPushLocalFeedback(activeRepoId, currentGen);
    }
    return localPushFeedback;
  });

  // 外部非快进状态、分支/HEAD 绑定、外部错误与运行中 operationId 的客户端状态同步状态槽
  let prevExternalRejectedNff: boolean = untrack(() =>
    deps.getRejectedNonFastForward(),
  );
  let lastObservedNffBinding: PushNffBinding | null = null;
  let lastTrackedSyncOpId: string | null = null;
  let lastTrackedPushOpId: string | null = null;

  const syncFeedback = $derived<SyncDerivedViewState | null>(
    deps.getEnabled()
      ? deriveSyncViewState({
          syncState: scopedExternalSyncState,
          pendingKind: scopedLocalSyncFeedback.pendingKind,
          localCancelling: scopedLocalSyncFeedback.localCancelling,
          localError: scopedLocalSyncFeedback.localError,
          localErrorOperationId:
            scopedLocalSyncFeedback.localErrorOperationId ?? null,
          localErrorToken: scopedLocalSyncFeedback.localErrorToken ?? null,
          dismissedExternalErrorRef: dismissedExternalSyncErrorRef,
          dismissedExternalErrorToken: dismissedExternalSyncErrorToken,
        })
      : null,
  );

  const pushFeedback = $derived<PushDerivedViewState | null>(
    deps.getEnabled()
      ? derivePushViewState({
          pushState: scopedExternalSyncState,
          rejectedNonFastForward: deps.getRejectedNonFastForward(),
          nonFastForwardDetail: deps.getNonFastForwardDetail(),
          nonFastForwardRefreshFailed:
            deps.getNonFastForwardRefreshFailed?.() ?? false,
          nonFastForwardRefreshError:
            deps.getNonFastForwardRefreshError?.() ?? null,
          nonFastForwardRefreshStatus:
            deps.getNonFastForwardRefreshStatus?.(),
          currentNffBinding,
          pendingPush: scopedLocalPushFeedback.pendingPush,
          localCancelling: scopedLocalPushFeedback.localCancelling,
          localError: scopedLocalPushFeedback.localError,
          localErrorOperationId:
            scopedLocalPushFeedback.localErrorOperationId ?? null,
          localErrorToken: scopedLocalPushFeedback.localErrorToken ?? null,
          localNonFastForwardRecord:
            scopedLocalPushFeedback.localNonFastForwardRecord,
          dismissedExternalErrorRef: dismissedExternalPushErrorRef,
          dismissedExternalErrorToken: dismissedExternalPushErrorToken,
          dismissedExternalNff,
        })
      : null,
  );

  /** 切仓或选择代次变化时重置全部外置本地反馈、关闭标记并作废全部旧操作令牌与挂起取消回调 */
  function resetOnRepoSwitch(): void {
    const nextRepoId = getCurrentRepoId();
    const nextGen = getCurrentGeneration();
    scopeRevision += 1;
    activeSyncOpToken = null;
    activePushOpToken = null;
    lastTrackedSyncOpId = null;
    lastTrackedPushOpId = null;
    lastObservedScope = { repoId: nextRepoId, generation: nextGen };
    localSyncFeedback = createEmptySyncLocalFeedback(nextRepoId, nextGen);
    localPushFeedback = createEmptyPushLocalFeedback(nextRepoId, nextGen);
    dismissedExternalSyncErrorRef = null;
    dismissedExternalSyncErrorToken = null;
    dismissedExternalPushErrorRef = null;
    dismissedExternalPushErrorToken = null;
    dismissedExternalNff = false;
  }

  /**
   * 供组件 $effect 调用的外部态收敛入口（避免在 .svelte.ts 模块顶层直接调用 $effect 触发 SSR effect_orphan）：
   * - 仓库或选择代次（含 A→B→A）变化时立即重置外置本地反馈与作用域令牌；
   * - 外部非快进清除或 (repoId, branchName, headOid) 变化时复位拒推状态与关闭标记；
   * - 外部错误清空时复位忽略标记；
   * - 同步/推送结束或切换 operationId 时复位本地取消中标记。
   */
  function syncExternalState(): void {
    const nextRepoId = deps.getSnapshot()?.repoId ?? null;
    const nextGen = deps.getSelectionGeneration();
    const extRejected = deps.getRejectedNonFastForward();
    const nextBinding = currentNffBinding;
    const extState = scopedExternalSyncState;
    const extErr = extState?.lastError ?? null;
    const extErrToken = extState?.lastErrorToken ?? null;
    const extOpId = extState?.operationId ?? extState?.lastOperationId ?? null;
    const extKind = extState?.kind ?? null;
    const extActive = extState?.active === true;
    const syncRunning = syncFeedback?.isRunning === true;
    const syncOpId = syncFeedback?.activeOperationId ?? null;
    const pushRunning = pushFeedback?.isRunning === true;
    const pushOpId = pushFeedback?.activeOperationId ?? null;

    untrack(() => {
      if (lastObservedScope === null) {
        lastObservedScope = { repoId: nextRepoId, generation: nextGen };
      } else if (
        lastObservedScope.repoId !== nextRepoId ||
        lastObservedScope.generation !== nextGen
      ) {
        resetOnRepoSwitch();
      }

      const transitionedToCleared = prevExternalRejectedNff && !extRejected;
      prevExternalRejectedNff = extRejected;
      if (!extRejected) {
        dismissedExternalNff = false;
        if (
          transitionedToCleared &&
          localPushFeedback.localNonFastForwardRecord !== null
        ) {
          localPushFeedback = {
            ...localPushFeedback,
            localNonFastForwardRecord: null,
          };
        }
      }

      const prevBinding = lastObservedNffBinding;
      const bindingChanged =
        prevBinding !== null &&
        (prevBinding.repoId !== nextBinding.repoId ||
          prevBinding.branchName !== nextBinding.branchName ||
          prevBinding.headOid !== nextBinding.headOid);
      lastObservedNffBinding = {
        repoId: nextBinding.repoId,
        branchName: nextBinding.branchName,
        headOid: nextBinding.headOid,
      };
      if (bindingChanged) {
        dismissedExternalNff = false;
        if (localPushFeedback.localNonFastForwardRecord !== null) {
          localPushFeedback = {
            ...localPushFeedback,
            localNonFastForwardRecord: null,
          };
        }
      }

      if (extErr === null) {
        if (dismissedExternalSyncErrorRef !== null || dismissedExternalSyncErrorToken !== null) {
          dismissedExternalSyncErrorRef = null;
          dismissedExternalSyncErrorToken = null;
        }
        if (dismissedExternalPushErrorRef !== null || dismissedExternalPushErrorToken !== null) {
          dismissedExternalPushErrorRef = null;
          dismissedExternalPushErrorToken = null;
        }
      }

      // 外部同步启动新操作或产生更新的同步错误（例如按钮 Fetch 失败后改用快捷键触发 Pull）时，
      // 立即清除过期本地按钮错误，避免旧错误遮蔽最新同步错误
      const extMatchesSyncChannel =
        extState !== null &&
        (extKind === null || extKind === 'fetch' || extKind === 'pull');
      if (
        extMatchesSyncChannel &&
        localSyncFeedback.pendingKind === null &&
        localSyncFeedback.localError !== null &&
        (extActive ||
          (extErrToken !== null &&
            extErrToken !== (localSyncFeedback.localErrorToken ?? null)) ||
          (extOpId !== null &&
            extOpId !== (localSyncFeedback.localErrorOperationId ?? null)))
      ) {
        localSyncFeedback = {
          ...localSyncFeedback,
          localError: null,
          localErrorOperationId: null,
          localErrorToken: null,
        };
      }

      const extMatchesPushChannel =
        extState !== null && (extKind === null || extKind === 'push');
      if (
        extMatchesPushChannel &&
        !localPushFeedback.pendingPush &&
        localPushFeedback.localError !== null &&
        (extActive ||
          (extErrToken !== null &&
            extErrToken !== (localPushFeedback.localErrorToken ?? null)) ||
          (extOpId !== null &&
            extOpId !== (localPushFeedback.localErrorOperationId ?? null)))
      ) {
        localPushFeedback = {
          ...localPushFeedback,
          localError: null,
          localErrorOperationId: null,
          localErrorToken: null,
        };
      }

      if (!syncRunning || syncOpId !== lastTrackedSyncOpId) {
        lastTrackedSyncOpId = syncOpId;
        if (localSyncFeedback.localCancelling) {
          localSyncFeedback = { ...localSyncFeedback, localCancelling: false };
        }
      }

      if (!pushRunning || pushOpId !== lastTrackedPushOpId) {
        lastTrackedPushOpId = pushOpId;
        if (localPushFeedback.localCancelling) {
          localPushFeedback = { ...localPushFeedback, localCancelling: false };
        }
      }
    });
  }

  /** 接收 Sync.svelte 本地反馈回写：严格核验当前仓库、选择代次与操作令牌，拒绝任何旧会话迟到写入 */
  function setLocalSyncFeedback(next: SyncLocalFeedbackState): void {
    if (!isCurrentActiveScope(next.repoId, next.selectionGeneration)) {
      return;
    }
    if (next.pendingKind !== null) {
      activeSyncOpToken = next.operationToken;
    } else if (
      next.operationToken !== null &&
      activeSyncOpToken !== null &&
      next.operationToken !== activeSyncOpToken
    ) {
      return;
    } else if (next.operationToken !== null && activeSyncOpToken === null) {
      activeSyncOpToken = next.operationToken;
    }
    localSyncFeedback = next;
  }

  /** 接收 Push.svelte 本地反馈回写：严格核验当前仓库、选择代次、操作令牌与非快进记录归属，拒绝旧会话迟到写入 */
  function setLocalPushFeedback(next: PushLocalFeedbackState): void {
    if (!isCurrentActiveScope(next.repoId, next.selectionGeneration)) {
      return;
    }
    if (next.pendingPush) {
      activePushOpToken = next.operationToken;
    } else if (
      next.operationToken !== null &&
      activePushOpToken !== null &&
      next.operationToken !== activePushOpToken
    ) {
      return;
    } else if (next.operationToken !== null && activePushOpToken === null) {
      activePushOpToken = next.operationToken;
    }
    const activeRepoId = getCurrentRepoId();
    const sanitizedNff =
      next.localNonFastForwardRecord !== null &&
      next.localNonFastForwardRecord.repoId === activeRepoId
        ? next.localNonFastForwardRecord
        : null;
    localPushFeedback = {
      ...next,
      localNonFastForwardRecord: sanitizedNff,
    };
  }

  async function cancelSync(): Promise<void> {
    const onCancel = deps.getOnCancelSync();
    if (
      syncFeedback === null ||
      !syncFeedback.isRunning ||
      syncFeedback.isCancelling ||
      onCancel === undefined
    ) {
      return;
    }
    const capturedRepoId = getCurrentRepoId();
    const capturedGen = getCurrentGeneration();
    if (capturedRepoId === null) {
      return;
    }
    // 取消前再次核验外部运行态仍归属当前仓库与当前选择代次
    const extBeforeCancel = scopedExternalSyncState;
    if (
      syncFeedback.externalRelevantActive &&
      (extBeforeCancel === null || !extBeforeCancel.active)
    ) {
      return;
    }
    const capturedScopeRev = scopeRevision;
    const capturedOpToken = activeSyncOpToken;
    const targetOpId = syncFeedback.activeOperationId;
    localSyncFeedback = {
      ...scopedLocalSyncFeedback,
      repoId: capturedRepoId,
      selectionGeneration: capturedGen,
      operationToken: capturedOpToken,
      localCancelling: true,
    };
    try {
      const accepted = await onCancel(targetOpId);
      if (
        capturedScopeRev !== scopeRevision ||
        !isCurrentActiveScope(capturedRepoId, capturedGen) ||
        activeSyncOpToken !== capturedOpToken ||
        (targetOpId !== null &&
          scopedExternalSyncState?.operationId !== targetOpId)
      ) {
        return;
      }
      if (accepted === false && syncFeedback?.activeOperationId === targetOpId) {
        localSyncFeedback = { ...localSyncFeedback, localCancelling: false };
      }
    } catch (err) {
      if (
        capturedScopeRev !== scopeRevision ||
        !isCurrentActiveScope(capturedRepoId, capturedGen) ||
        activeSyncOpToken !== capturedOpToken ||
        (targetOpId !== null &&
          scopedExternalSyncState?.operationId !== targetOpId)
      ) {
        return;
      }
      cancelErrSeq += 1;
      localSyncFeedback = {
        ...localSyncFeedback,
        localCancelling: false,
        localError: redactCommandError(normalizeCommandError(err)),
        localErrorOperationId: targetOpId,
        localErrorToken: `docked-sync-cancel-err-${capturedRepoId}-${capturedGen}-${cancelErrSeq}`,
      };
    }
  }

  function dismissSyncError(): void {
    const visibleError = syncFeedback?.effectiveError ?? null;
    if (visibleError === null || syncFeedback === null) {
      return;
    }
    const currentRepoId = getCurrentRepoId();
    const currentGen = getCurrentGeneration();
    const currentOpToken = activeSyncOpToken;
    const visibleSource = syncFeedback.effectiveErrorSource;
    const visibleErrorOpId = syncFeedback.effectiveErrorOperationId;
    const visibleErrorToken = syncFeedback.effectiveErrorToken;
    const ext = scopedExternalSyncState;
    const extMatchesSyncChannel =
      ext !== null &&
      ext.lastError !== null &&
      (ext.kind === null || ext.kind === 'fetch' || ext.kind === 'pull');

    if (
      visibleSource === 'local' ||
      (localSyncFeedback.localError !== null &&
        (localSyncFeedback.localErrorToken ?? null) === visibleErrorToken)
    ) {
      localSyncFeedback = {
        ...scopedLocalSyncFeedback,
        repoId: currentRepoId,
        selectionGeneration: currentGen,
        operationToken: currentOpToken,
        localError: null,
        localErrorOperationId: null,
        localErrorToken: null,
      };
    }
    const shouldDismissExternal =
      extMatchesSyncChannel &&
      (visibleSource === 'external' ||
        (ext.lastErrorToken != null &&
          ext.lastErrorToken === visibleErrorToken) ||
        (ext.lastErrorToken == null &&
          visibleErrorToken === null &&
          ext.lastError === visibleError));
    if (shouldDismissExternal && ext !== null && ext.lastError !== null) {
      dismissedExternalSyncErrorRef = ext.lastError;
      dismissedExternalSyncErrorToken = ext.lastErrorToken ?? null;
    }
    deps.getOnDismissSyncError()?.({
      repoId: currentRepoId,
      selectionGeneration: currentGen,
      channel: 'sync',
      operationId: visibleErrorOpId,
      operationToken: currentOpToken,
      errorToken: visibleErrorToken,
      errorSource: visibleSource,
      error: visibleError,
    });
  }

  async function cancelPush(): Promise<void> {
    const onCancel = deps.getOnCancelSync();
    if (
      pushFeedback === null ||
      !pushFeedback.isRunning ||
      pushFeedback.isCancelling ||
      onCancel === undefined
    ) {
      return;
    }
    const capturedRepoId = getCurrentRepoId();
    const capturedGen = getCurrentGeneration();
    if (capturedRepoId === null) {
      return;
    }
    const extBeforeCancel = scopedExternalSyncState;
    if (
      pushFeedback.externalPushActive &&
      (extBeforeCancel === null || !extBeforeCancel.active)
    ) {
      return;
    }
    const capturedScopeRev = scopeRevision;
    const capturedOpToken = activePushOpToken;
    const targetOpId = pushFeedback.activeOperationId;
    localPushFeedback = {
      ...scopedLocalPushFeedback,
      repoId: capturedRepoId,
      selectionGeneration: capturedGen,
      operationToken: capturedOpToken,
      localCancelling: true,
    };
    try {
      const accepted = await onCancel(targetOpId);
      if (
        capturedScopeRev !== scopeRevision ||
        !isCurrentActiveScope(capturedRepoId, capturedGen) ||
        activePushOpToken !== capturedOpToken ||
        (targetOpId !== null &&
          scopedExternalSyncState?.operationId !== targetOpId)
      ) {
        return;
      }
      if (accepted === false && pushFeedback?.activeOperationId === targetOpId) {
        localPushFeedback = { ...localPushFeedback, localCancelling: false };
      }
    } catch (err) {
      if (
        capturedScopeRev !== scopeRevision ||
        !isCurrentActiveScope(capturedRepoId, capturedGen) ||
        activePushOpToken !== capturedOpToken ||
        (targetOpId !== null &&
          scopedExternalSyncState?.operationId !== targetOpId)
      ) {
        return;
      }
      cancelErrSeq += 1;
      localPushFeedback = {
        ...localPushFeedback,
        localCancelling: false,
        localError: redactCommandError(normalizeCommandError(err)),
        localErrorOperationId: targetOpId,
        localErrorToken: `docked-push-cancel-err-${capturedRepoId}-${capturedGen}-${cancelErrSeq}`,
      };
    }
  }

  function dismissPushNff(): void {
    if (pushFeedback === null || !pushFeedback.showNonFastForward) {
      return;
    }
    const currentRepoId = getCurrentRepoId();
    const currentGen = getCurrentGeneration();
    const currentOpToken = activePushOpToken;
    const ext = scopedExternalSyncState;
    localPushFeedback = {
      ...scopedLocalPushFeedback,
      repoId: currentRepoId,
      selectionGeneration: currentGen,
      operationToken: currentOpToken,
      localNonFastForwardRecord: null,
    };
    dismissedExternalNff = true;
    deps.getOnDismissSyncError()?.({
      repoId: currentRepoId,
      selectionGeneration: currentGen,
      channel: 'push_nff',
      operationId: ext?.operationId ?? ext?.lastOperationId ?? null,
      operationToken: currentOpToken,
      error: null,
    });
  }

  function dismissPushError(): void {
    const visibleError = pushFeedback?.effectiveError ?? null;
    if (visibleError === null || pushFeedback === null) {
      return;
    }
    const currentRepoId = getCurrentRepoId();
    const currentGen = getCurrentGeneration();
    const currentOpToken = activePushOpToken;
    const visibleSource = pushFeedback.effectiveErrorSource;
    const visibleErrorOpId = pushFeedback.effectiveErrorOperationId;
    const visibleErrorToken = pushFeedback.effectiveErrorToken;
    const ext = scopedExternalSyncState;
    const extMatchesPushChannel =
      ext !== null &&
      ext.lastError !== null &&
      (ext.kind === 'push' || ext.kind === null);

    if (
      visibleSource === 'local' ||
      (localPushFeedback.localError !== null &&
        (localPushFeedback.localErrorToken ?? null) === visibleErrorToken)
    ) {
      localPushFeedback = {
        ...scopedLocalPushFeedback,
        repoId: currentRepoId,
        selectionGeneration: currentGen,
        operationToken: currentOpToken,
        localError: null,
        localErrorOperationId: null,
        localErrorToken: null,
      };
    }
    const shouldDismissExternal =
      extMatchesPushChannel &&
      (visibleSource === 'external' ||
        (ext.lastErrorToken != null &&
          ext.lastErrorToken === visibleErrorToken) ||
        (ext.lastErrorToken == null &&
          visibleErrorToken === null &&
          ext.lastError === visibleError));
    if (shouldDismissExternal && ext !== null && ext.lastError !== null) {
      dismissedExternalPushErrorRef = ext.lastError;
      dismissedExternalPushErrorToken = ext.lastErrorToken ?? null;
    }
    deps.getOnDismissSyncError()?.({
      repoId: currentRepoId,
      selectionGeneration: currentGen,
      channel: 'push',
      operationId: visibleErrorOpId,
      operationToken: currentOpToken,
      errorToken: visibleErrorToken,
      errorSource: visibleSource,
      error: visibleError,
    });
  }

  return {
    get syncFeedback() {
      return syncFeedback;
    },
    get pushFeedback() {
      return pushFeedback;
    },
    syncExternalState,
    resetOnRepoSwitch,
    setLocalSyncFeedback,
    setLocalPushFeedback,
    cancelSync,
    dismissSyncError,
    cancelPush,
    dismissPushNff,
    dismissPushError,
  };
}
