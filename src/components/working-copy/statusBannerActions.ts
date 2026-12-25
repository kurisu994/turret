import { normalizeCommandError } from '$lib/ipc';
import type { RepoOperationKind, RepoSnapshot } from '$lib/ipc';
import type {
  StatusBannerActionKind,
  StatusBannerOperationContext,
  StatusBannerRetryTarget,
  StatusBannerRetryHandlers,
  StatusBannerExecuteOptions,
  StatusBannerActionState,
  StatusBannerActionResult,
  StatusBannerActionCoordinator,
} from './statusBannerTypes';
import {
  buildOperationContextFromSnapshot,
  isRetryTargetMatchingContext,
  evaluateRetryTargetEligibility,
} from './statusBannerModel';

/** 创建状态横幅异步动作协调器：基于仓库代际与请求令牌严格隔离跨仓异步回调，绑定重试上下文并绝不显示假成功 */
export function createStatusBannerActionCoordinator(
  onStateChange?: (state: StatusBannerActionState) => void,
): StatusBannerActionCoordinator {
  let generation = 1;
  let activeRepoId: string | null = null;
  let repoBound = false;
  let nextTokenSeq = 0;
  let activeRequestToken: number | null = null;

  let state: StatusBannerActionState = {
    generation,
    repoId: activeRepoId,
    pendingAction: null,
    pendingTargetPath: null,
    actionError: null,
    lastFailedAction: null,
    lastFailedTargetPath: null,
    lastFailedContext: null,
    optimisticSuccessDisplayed: false,
  };

  const emit = (next: StatusBannerActionState): void => {
    state = next;
    onStateChange?.({ ...state });
  };

  const resetInternal = (nextRepoId?: string | null, bindRepo = false): number => {
    generation += 1;
    if (nextRepoId !== undefined) {
      activeRepoId = nextRepoId;
      if (bindRepo) {
        repoBound = true;
      }
    }
    activeRequestToken = null;
    emit({
      generation,
      repoId: activeRepoId,
      pendingAction: null,
      pendingTargetPath: null,
      actionError: null,
      lastFailedAction: null,
      lastFailedTargetPath: null,
      lastFailedContext: null,
      optimisticSuccessDisplayed: false,
    });
    return generation;
  };

  const resolveExecuteOptions = (
    targetPathOrOptions: string | null | StatusBannerExecuteOptions | undefined,
  ): {
    targetPath: string | null;
    explicitRepoId: string | null | undefined;
    operationKind: RepoOperationKind;
    operationToken: string | null;
    stateVersion: number | null;
    indexVersion: number | null;
    headOid: string | null;
  } => {
    if (
      targetPathOrOptions === undefined ||
      targetPathOrOptions === null ||
      typeof targetPathOrOptions === 'string'
    ) {
      return {
        targetPath: targetPathOrOptions ?? null,
        explicitRepoId: undefined,
        operationKind: 'None',
        operationToken: null,
        stateVersion: null,
        indexVersion: null,
        headOid: null,
      };
    }

    const ctx = targetPathOrOptions.context ?? null;
    const explicitRepoId =
      targetPathOrOptions.repoId !== undefined
        ? targetPathOrOptions.repoId
        : ctx !== null
          ? ctx.repoId
          : undefined;

    return {
      targetPath: targetPathOrOptions.targetPath ?? null,
      explicitRepoId,
      operationKind:
        targetPathOrOptions.operationKind ?? ctx?.operationKind ?? 'None',
      operationToken:
        targetPathOrOptions.operationToken !== undefined
          ? targetPathOrOptions.operationToken
          : (ctx?.operationToken ?? null),
      stateVersion:
        targetPathOrOptions.stateVersion !== undefined
          ? targetPathOrOptions.stateVersion
          : (ctx?.stateVersion ?? null),
      indexVersion:
        targetPathOrOptions.indexVersion !== undefined
          ? targetPathOrOptions.indexVersion
          : (ctx?.indexVersion ?? null),
      headOid:
        targetPathOrOptions.headOid !== undefined
          ? targetPathOrOptions.headOid
          : (ctx?.headOid ?? null),
    };
  };

  const coordinatorApi: StatusBannerActionCoordinator = {
    getState(): StatusBannerActionState {
      return { ...state };
    },

    getGeneration(): number {
      return generation;
    },

    getRepoId(): string | null {
      return activeRepoId;
    },

    setRepoId(repoId: string | null): number {
      const wasBound = repoBound;
      repoBound = true;
      if (!wasBound && repoId === activeRepoId) {
        return generation;
      }
      if (repoId !== activeRepoId) {
        return resetInternal(repoId, true);
      }
      return generation;
    },

    syncContext(context: StatusBannerOperationContext | null): void {
      if (state.lastFailedContext === null) {
        return;
      }
      if (!isRetryTargetMatchingContext(state.lastFailedContext, context)) {
        emit({
          ...state,
          lastFailedAction: null,
          lastFailedTargetPath: null,
          lastFailedContext: null,
        });
      }
    },

    async execute(
      action: StatusBannerActionKind,
      runner: () => void | Promise<void>,
      targetPathOrOptions?: string | null | StatusBannerExecuteOptions,
    ): Promise<StatusBannerActionResult> {
      const resolved = resolveExecuteOptions(targetPathOrOptions);

      // 已绑定仓库时，来自旧仓或非当前仓的调用直接拒绝，绝不污染当前仓状态
      if (
        repoBound &&
        resolved.explicitRepoId !== undefined &&
        resolved.explicitRepoId !== activeRepoId
      ) {
        return {
          ok: false,
          skipped: true,
          stale: true,
          error: null,
        };
      }

      if (activeRequestToken !== null || state.pendingAction !== null) {
        return {
          ok: false,
          skipped: true,
          stale: false,
          error: null,
        };
      }

      if (
        !repoBound &&
        resolved.explicitRepoId !== undefined &&
        resolved.explicitRepoId !== activeRepoId
      ) {
        activeRepoId = resolved.explicitRepoId;
      }

      const requestGeneration = generation;
      const requestRepoId =
        resolved.explicitRepoId !== undefined ? resolved.explicitRepoId : activeRepoId;
      const token = ++nextTokenSeq;
      activeRequestToken = token;

      emit({
        generation: requestGeneration,
        repoId: requestRepoId,
        pendingAction: action,
        pendingTargetPath: resolved.targetPath,
        actionError: null,
        lastFailedAction: state.lastFailedAction,
        lastFailedTargetPath: state.lastFailedTargetPath,
        lastFailedContext: state.lastFailedContext,
        optimisticSuccessDisplayed: false,
      });

      try {
        await runner();
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          activeRequestToken !== token
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            error: null,
          };
        }
        activeRequestToken = null;
        emit({
          generation,
          repoId: activeRepoId,
          pendingAction: null,
          pendingTargetPath: null,
          actionError: null,
          lastFailedAction: null,
          lastFailedTargetPath: null,
          lastFailedContext: null,
          optimisticSuccessDisplayed: false,
        });
        return {
          ok: true,
          skipped: false,
          stale: false,
          error: null,
        };
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          activeRequestToken !== token
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            error: normalized,
          };
        }
        activeRequestToken = null;
        const retryTarget: StatusBannerRetryTarget = {
          action,
          targetPath: resolved.targetPath,
          errorCode: normalized.code,
          errorOperationId: normalized.operationId ?? null,
          retryable: normalized.retryable,
          repoId: requestRepoId,
          operationKind: resolved.operationKind,
          operationToken: resolved.operationToken,
          stateVersion: resolved.stateVersion,
          indexVersion: resolved.indexVersion,
          headOid: resolved.headOid,
        };
        emit({
          generation,
          repoId: activeRepoId,
          pendingAction: null,
          pendingTargetPath: null,
          actionError: normalized,
          lastFailedAction: action,
          lastFailedTargetPath: resolved.targetPath,
          lastFailedContext: retryTarget,
          optimisticSuccessDisplayed: false,
        });
        return {
          ok: false,
          skipped: false,
          stale: false,
          error: normalized,
        };
      }
    },

    async retry(
      snapshot: RepoSnapshot | null,
      handlers: StatusBannerRetryHandlers,
      options?: {
        context?: StatusBannerOperationContext | null;
        isBusy?: boolean;
      },
    ): Promise<StatusBannerActionResult> {
      const target = state.lastFailedContext;
      const currentContext =
        options?.context !== undefined
          ? options.context
          : buildOperationContextFromSnapshot(snapshot);
      const contextMatches = isRetryTargetMatchingContext(target, currentContext);

      // 上下文已变化时先失效旧重试目标，绝不将旧操作（如旧 Abort）误派发到新操作
      if (target !== null && !contextMatches) {
        emit({
          ...state,
          lastFailedAction: null,
          lastFailedTargetPath: null,
          lastFailedContext: null,
        });
        return {
          ok: false,
          skipped: true,
          stale: true,
          error: null,
        };
      }

      const eligibility = evaluateRetryTargetEligibility(
        target,
        snapshot,
        currentContext,
        Boolean(options?.isBusy) || state.pendingAction !== null,
        handlers,
      );
      if (!eligibility.allowed || target === null) {
        return {
          ok: false,
          skipped: true,
          stale: false,
          error: null,
        };
      }

      // open_editor 重试优先直接复发外部编辑器打开，而非回落到通用仓库快照重扫回调
      if (target.action === 'open_editor') {
        const targetPath = target.targetPath;
        const handler = handlers.onOpenInEditor;
        if (!targetPath || !handler) {
          return { ok: false, skipped: true, stale: false, error: null };
        }
        return await coordinatorApi.execute(
          'open_editor',
          () => handler(targetPath),
          {
            targetPath,
            context: currentContext,
          },
        );
      }

      const customRetryHandler = handlers.onRetryError;
      if (customRetryHandler && state.actionError !== null) {
        const targetErr = state.actionError;
        return await coordinatorApi.execute(
          'retry',
          () => customRetryHandler(targetErr),
          {
            targetPath: target.targetPath,
            context: currentContext,
          },
        );
      }

      switch (target.action) {
        case 'continue': {
          const handler = handlers.onContinueOperation;
          if (!handler) {
            return { ok: false, skipped: true, stale: false, error: null };
          }
          return await coordinatorApi.execute('continue', () => handler(), {
            context: currentContext,
          });
        }
        case 'skip': {
          const handler = handlers.onSkipOperation;
          if (!handler || snapshot?.operationKind === 'Merging') {
            return { ok: false, skipped: true, stale: false, error: null };
          }
          return await coordinatorApi.execute('skip', () => handler(), {
            context: currentContext,
          });
        }
        case 'abort': {
          const handler = handlers.onAbortOperation;
          if (!handler) {
            return { ok: false, skipped: true, stale: false, error: null };
          }
          return await coordinatorApi.execute('abort', () => handler(), {
            context: currentContext,
          });
        }
        case 'create_branch': {
          const oid = snapshot?.headOid ?? null;
          const handler = handlers.onCreateBranchAtHead;
          if (!oid || !handler) {
            return { ok: false, skipped: true, stale: false, error: null };
          }
          return await coordinatorApi.execute('create_branch', () => handler(oid), {
            context: currentContext,
          });
        }
        case 'retry': {
          return { ok: false, skipped: true, stale: false, error: null };
        }
      }
    },

    clearError(): void {
      emit({
        ...state,
        actionError: null,
        lastFailedAction: null,
        lastFailedTargetPath: null,
        lastFailedContext: null,
      });
    },

    reset(nextRepoId?: string | null): void {
      resetInternal(nextRepoId, nextRepoId !== undefined);
    },
  };

  return coordinatorApi;
}
