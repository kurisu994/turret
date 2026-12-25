// AiControls 组件与单测共用的按钮状态机、动作表注册及 Cmd/Ctrl+Shift+G 防双触发控制器

import { getActionById, type ActionRuntimeContext } from '$lib/actions';
import type { RepoSnapshot } from '$lib/ipc';
import {
  actionsStore,
  shouldInterceptShortcut,
  type ActionsStore,
} from '$stores/actions.svelte';
import {
  buildAiControlsActionContext,
  canGenerateAiForCurrentMode,
  computeAiGenerateDisabledReason,
  formatAiControlsStatusText,
  type AiControlsControllerSource,
  type AiControlsShortcutResult,
} from './ai-controls-status';
import { getAiErrorGuidance } from './ai-readiness';
import { sanitizeAiError } from './ai-redaction';
import {
  detectAiShortcutPlatform,
  getAiGenerateShortcutLabel,
  matchesAiGenerateShortcut,
} from './ai-shortcuts';
import type {
  AiCancelLifecycleEvent,
  AiCancelRetryResult,
  AiGenerationHandle,
  AiKeyboardEventLike,
  AiStopGenerationResult,
  AiStreamCancelReason,
  DomFocusElementLike,
  StopAiGenerationOptions,
} from './ai-types';
import { normalizeOid } from './primitives';
import type { DraftStore } from './store.svelte';
import {
  AI_GENERATE_ACTION_ID,
  type AiControlsUiState,
  type AiShortcutPlatform,
  type AiStreamApplyMode,
  type AppError,
} from './types';

export type {
  AiControlsControllerSource,
  AiControlsShortcutResult,
} from './ai-controls-status';

/** 记录已被处理的键盘事件对象，避免局部监听与全局动作分发对同一事件双触发 */
const handledAiShortcutEvents = new WeakSet<object>();

/** 创建 AiControls 组件与单测共用的按钮状态机、动作表注册及 Cmd/Ctrl+Shift+G 防双触发控制器 */
export function createAiControlsController(source: AiControlsControllerSource) {
  const lastActionHandleRef: { current: AiGenerationHandle | null } = { current: null };
  let lastSyncedStore: DraftStore | undefined = undefined;
  let lastSyncedIndexVersion: number | undefined = undefined;
  let lastSyncedHeadOid: string | null | undefined = undefined;
  let activeUnregisterAction: (() => void) | null = null;

  function resolveStore(): DraftStore {
    return source.getStore();
  }

  function resolveActions(): ActionsStore | null {
    const provided = source.getActions?.();
    return provided === undefined ? actionsStore : provided;
  }

  function resolveSnapshot(): RepoSnapshot | null | undefined {
    return source.getSnapshot?.();
  }

  function resolvePlatform(): AiShortcutPlatform {
    return source.getPlatform?.() ?? detectAiShortcutPlatform();
  }

  // P0-04：默认未配置（false），必须由真实设置与凭据就绪态显式开启，绝不静默回退默认外部服务
  function resolveAiConfigured(): boolean {
    return source.getAiConfigured?.() ?? false;
  }

  function resolveAllowAmendWithoutStaged(): boolean {
    return source.getAllowAmendWithoutStaged?.() ?? true;
  }

  function resolveIsBusy(): boolean {
    return source.getIsBusy?.() ?? false;
  }

  function resolveApplyMode(): AiStreamApplyMode {
    return source.getApplyMode?.() ?? 'preview';
  }

  function computeIsRepoMismatch(): boolean {
    const snap = resolveSnapshot();
    if (snap === undefined) {
      return false;
    }
    const snapRepoId = snap?.repoId ?? null;
    return resolveStore().repoId !== snapRepoId;
  }

  function computeHasStagedChanges(): boolean {
    const snap = resolveSnapshot();
    if (snap === undefined) {
      return true;
    }
    return snap?.allowedActions.hasStagedChanges ?? false;
  }

  function computeCanGenerateForMode(): boolean {
    return canGenerateAiForCurrentMode({
      store: resolveStore(),
      snapshot: resolveSnapshot(),
      allowAmendWithoutStaged: resolveAllowAmendWithoutStaged(),
    });
  }

  function computeDisabledReason(): string | null {
    return computeAiGenerateDisabledReason({
      store: resolveStore(),
      snapshot: resolveSnapshot(),
      aiConfigured: resolveAiConfigured(),
      customUnconfiguredReason: source.getAiUnconfiguredReason?.(),
      allowAmendWithoutStaged: resolveAllowAmendWithoutStaged(),
      isBusy: resolveIsBusy(),
    });
  }

  function buildActionContext(
    override?: Partial<ActionRuntimeContext>,
    eventTarget?: EventTarget | DomFocusElementLike | null,
  ): ActionRuntimeContext {
    return buildAiControlsActionContext({
      store: resolveStore(),
      actions: resolveActions(),
      snapshot: resolveSnapshot(),
      canGenerateForMode: computeCanGenerateForMode(),
      isBusy: resolveIsBusy(),
      override,
      eventTarget,
    });
  }

  /** 释放旧 Store 绑定或组件销毁时，主动取消并清理所属在途 AI 请求（P1-16） */
  function releaseStoreBinding(
    targetStore: DraftStore | undefined = lastSyncedStore ?? resolveStore(),
    reason: AiStreamCancelReason = 'disposed',
  ): Promise<void> {
    if (targetStore === undefined) {
      return Promise.resolve();
    }
    if (targetStore.isGenerating) {
      return targetStore.stopAiGeneration(reason).then(() => undefined);
    }
    return Promise.resolve();
  }

  /** 将最新仓库快照同步到绑定的 DraftStore，处理换绑、切仓、indexVersion 与 HEAD 漂移取消保护 */
  function syncSnapshot(snapshot: RepoSnapshot | null | undefined): void {
    const store = resolveStore();
    if (lastSyncedStore !== store) {
      // P1-16：换绑到新的 DraftStore 时，立即中止并清理旧 Store 残留的在途 AI 请求
      if (lastSyncedStore !== undefined && lastSyncedStore.isGenerating) {
        void lastSyncedStore.stopAiGeneration('repo_switch');
      }
      lastSyncedStore = store;
      lastSyncedIndexVersion = undefined;
      lastSyncedHeadOid = undefined;
    }

    const customWindowId = source.getWindowId?.();
    if (customWindowId && customWindowId.trim().length > 0) {
      store.setWindowId(customWindowId);
    }

    if (snapshot === undefined) {
      return;
    }
    const nextRepoId = snapshot?.repoId ?? null;
    const nextIndexVersion = snapshot?.indexVersion;
    const nextHeadOid = snapshot?.headOid ?? null;

    if (store.repoId !== nextRepoId) {
      store.resetForRepoSwitch(nextRepoId, nextIndexVersion ?? null, nextHeadOid);
      if (snapshot !== null) {
        store.syncRepoMetadata(snapshot);
      }
    } else if (snapshot !== null) {
      if (
        nextIndexVersion !== undefined &&
        lastSyncedIndexVersion !== undefined &&
        nextIndexVersion !== lastSyncedIndexVersion
      ) {
        store.onIndexVersionChanged(nextIndexVersion);
      } else if (nextIndexVersion !== undefined && lastSyncedIndexVersion === undefined) {
        store.syncRepoSnapshot(snapshot);
      }
      store.syncRepoMetadata(snapshot);
      // P1-14：即使 indexVersion 未变，只要 HEAD OID 变化也立即中止旧流并作废旧预览
      if (
        lastSyncedHeadOid === undefined ||
        normalizeOid(nextHeadOid) !== normalizeOid(lastSyncedHeadOid)
      ) {
        store.onHeadOidChanged(nextHeadOid);
      }
    }

    lastSyncedIndexVersion = nextIndexVersion;
    lastSyncedHeadOid = snapshot === null ? undefined : nextHeadOid;
  }

  function invokeGeneration(replaceActive: boolean): AiGenerationHandle {
    const store = resolveStore();
    const disabledReason = computeDisabledReason();
    if (disabledReason !== null) {
      return {
        started: false,
        skipReason: 'invalid_params',
        request: null,
        identity: null,
        done: Promise.resolve({
          requestId: null,
          operationId: null,
          terminal: 'rejected',
          reason: null,
          error: null,
          subject: store.subject,
          body: store.body,
        }),
      };
    }

    const snap = resolveSnapshot();
    const targetRepoId = snap?.repoId ?? store.repoId ?? '';
    const targetIndexVersion = snap?.indexVersion ?? 1;
    const targetBaseOid = store.resolveAiBaseOid(snap?.headOid ?? null);
    const targetWindowId = source.getWindowId?.();
    const activeBinding =
      source.getAiConfigBinding?.() ?? store.confirmedAiConfigBinding;

    const handle = store.startAiGeneration(
      {
        repoId: targetRepoId,
        indexVersion: targetIndexVersion,
        baseOid: targetBaseOid,
        commitMode: store.commitMode,
        applyMode: resolveApplyMode(),
        ...(targetWindowId !== undefined ? { windowId: targetWindowId } : {}),
        ...(activeBinding !== null && activeBinding !== undefined
          ? {
              configVersion: activeBinding.configVersion,
              expectedBaseUrl: activeBinding.expectedBaseUrl,
              expectedModel: activeBinding.expectedModel,
            }
          : {}),
      },
      {
        transport: source.getTransport?.(),
        replaceActive,
        onCancel: (_identity, reason) => {
          source.onGenerateCancel?.(reason);
        },
        onCancelError: source.onCancelError,
      },
    );

    if (handle.started && handle.request !== null) {
      source.onGenerateStart?.(handle.request);
    }

    return handle;
  }

  /** 启动一次新的 AI 生成（若当前已在流式生成中则忽略重复触发） */
  function startGenerate(): AiGenerationHandle {
    return invokeGeneration(false);
  }

  /** 重新生成：若当前正在流式生成中，先取消底层旧请求再以全新 requestId 启动新生成 */
  function regenerate(): AiGenerationHandle {
    return invokeGeneration(true);
  }

  /** 停止当前进行中的 AI 生成并返回结构化取消结果（10E P0-05 / P0-06） */
  function stop(
    reason: AiStreamCancelReason = 'user_cancel',
    options?: StopAiGenerationOptions,
  ): Promise<AiStopGenerationResult> {
    return resolveStore().stopAiGeneration(reason, options);
  }

  /** 显式重试指定或最近失败的底层取消请求（10E P0-05） */
  function retryCancel(requestId?: string): Promise<AiCancelRetryResult> {
    const store = resolveStore();
    const explicitId =
      requestId && requestId.trim().length > 0
        ? requestId.trim()
        : (store.lastCancelErrorRequestId ?? undefined);
    return store.retryCancelAiGeneration(explicitId);
  }

  /** 在 actionsStore 注册 `composer.ai_generate` 统一动作处理器，返回清理函数 */
  function mountActionHandler(): () => void {
    activeUnregisterAction?.();
    activeUnregisterAction = null;
    const actions = resolveActions();
    if (actions === null) {
      return () => {};
    }
    const unregister = actions.registerHandler(AI_GENERATE_ACTION_ID, () => {
      lastActionHandleRef.current = startGenerate();
    });
    activeUnregisterAction = unregister;
    return () => {
      if (activeUnregisterAction === unregister) {
        activeUnregisterAction = null;
      }
      unregister();
    };
  }

  /** 销毁控制器：注销动作处理器并主动取消所属在途 AI 请求（P1-16） */
  function dispose(): Promise<void> {
    activeUnregisterAction?.();
    activeUnregisterAction = null;
    const bound = lastSyncedStore ?? resolveStore();
    lastSyncedStore = undefined;
    lastSyncedIndexVersion = undefined;
    lastSyncedHeadOid = undefined;
    return releaseStoreBinding(bound, 'disposed');
  }

  /** 优先经由 actionsStore 统一分发生成动作，在动作波次尚未开放时回退至同一处理器执行 */
  async function triggerGenerate(
    ctxOverride?: Partial<ActionRuntimeContext>,
  ): Promise<AiGenerationHandle> {
    const store = resolveStore();
    if (store.isGenerating) {
      return startGenerate();
    }
    const disabledReason = computeDisabledReason();
    if (disabledReason !== null) {
      return startGenerate();
    }

    const actions = resolveActions();
    const ctx = buildActionContext(ctxOverride);
    if (actions !== null && actions.canExecute(AI_GENERATE_ACTION_ID, ctx)) {
      lastActionHandleRef.current = null;
      const result = await actions.dispatchAction(AI_GENERATE_ACTION_ID, ctx);
      if (result.executed && lastActionHandleRef.current !== null) {
        return lastActionHandleRef.current;
      }
    }

    return startGenerate();
  }

  /** 处理键盘快捷键 Cmd/Ctrl+Shift+G：依据真实 DOM 焦点与动作表作用域裁决，严防局部与全局双触发（P1-17） */
  async function handleKeyDown(
    event: AiKeyboardEventLike,
    ctxOverride?: Partial<ActionRuntimeContext>,
  ): Promise<AiControlsShortcutResult> {
    if (event.defaultPrevented === true || handledAiShortcutEvents.has(event)) {
      return {
        handled: false,
        triggered: false,
        reason: 'already_handled',
      };
    }

    const platform = resolvePlatform();
    if (!matchesAiGenerateShortcut(event, platform)) {
      return {
        handled: false,
        triggered: false,
        reason: 'unmatched',
      };
    }

    const actionDef = getActionById(AI_GENERATE_ACTION_ID);
    const ctx = buildActionContext(ctxOverride, event.target);
    if (actionDef !== undefined && !shouldInterceptShortcut(actionDef, ctx)) {
      return {
        handled: false,
        triggered: false,
        reason: 'scope_mismatch',
      };
    }

    if (event.repeat === true) {
      handledAiShortcutEvents.add(event);
      event.preventDefault?.();
      event.stopPropagation?.();
      return {
        handled: true,
        triggered: false,
        reason: 'ignored_repeat',
      };
    }

    const store = resolveStore();
    if (store.isGenerating) {
      handledAiShortcutEvents.add(event);
      event.preventDefault?.();
      event.stopPropagation?.();
      return {
        handled: true,
        triggered: false,
        reason: 'already_streaming',
      };
    }

    const disabledReason = computeDisabledReason();
    if (disabledReason !== null) {
      return {
        handled: false,
        triggered: false,
        reason: 'disabled',
        disabledReason,
      };
    }

    handledAiShortcutEvents.add(event);
    event.preventDefault?.();
    event.stopPropagation?.();

    const actions = resolveActions();
    if (actions !== null && actions.canExecute(AI_GENERATE_ACTION_ID, ctx)) {
      lastActionHandleRef.current = null;
      const dispatchRes = await actions.dispatchAction(AI_GENERATE_ACTION_ID, ctx);
      if (dispatchRes.executed) {
        const currentHandle = lastActionHandleRef.current as AiGenerationHandle | null;
        const dispatchedHandle = currentHandle ?? undefined;
        return {
          handled: true,
          triggered: dispatchedHandle?.started ?? true,
          reason: 'dispatched_via_actions',
          handle: dispatchedHandle,
        };
      }
    }

    const handle = startGenerate();
    return {
      handled: true,
      triggered: handle.started,
      reason: handle.started ? 'triggered_directly' : 'already_streaming',
      handle,
    };
  }

  return {
    get uiState(): AiControlsUiState {
      return resolveStore().aiUiState;
    },
    get isGenerating(): boolean {
      return resolveStore().isGenerating;
    },
    get shortcutLabel(): string {
      return getAiGenerateShortcutLabel(resolvePlatform());
    },
    get isRepoBindingMismatch(): boolean {
      return computeIsRepoMismatch();
    },
    get hasStagedChanges(): boolean {
      return computeHasStagedChanges();
    },
    get aiConfigured(): boolean {
      return resolveAiConfigured();
    },
    get generateDisabledReason(): string | null {
      return computeDisabledReason();
    },
    get canStartGenerate(): boolean {
      return !resolveStore().isGenerating && computeDisabledReason() === null;
    },
    get canRegenerate(): boolean {
      return computeDisabledReason() === null;
    },
    get canStop(): boolean {
      return resolveStore().isGenerating;
    },
    get sanitizedError(): AppError | null {
      return sanitizeAiError(resolveStore().streamError);
    },
    get errorGuidance(): string | null {
      return getAiErrorGuidance(sanitizeAiError(resolveStore().streamError));
    },
    get lastCancelError(): AppError | null {
      return sanitizeAiError(resolveStore().lastCancelError);
    },
    get lastCancelErrorRequestId(): string | null {
      return resolveStore().lastCancelErrorRequestId;
    },
    get activeCancelLifecycle(): AiCancelLifecycleEvent | null {
      const store = resolveStore();
      void store.cancelLifecycleVersion;
      const reqId = store.activeStream?.requestId ?? null;
      return reqId !== null ? store.getCancelLifecycle(reqId) : store.lastCancelLifecycle;
    },
    get statusText(): string {
      return formatAiControlsStatusText(resolveStore());
    },
    syncSnapshot,
    releaseStoreBinding,
    dispose,
    buildActionContext,
    startGenerate,
    regenerate,
    stop,
    retryCancel,
    mountActionHandler,
    triggerGenerate,
    handleKeyDown,
  };
}

export type AiControlsController = ReturnType<typeof createAiControlsController>;
