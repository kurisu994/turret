// AiControls 能力门控、DOM 焦点动作上下文构建与状态提示文案计算（纯函数）

import type { ActionRuntimeContext, FocusScope } from '$lib/actions';
import type { AiGenerateCommitRequest, RepoSnapshot } from '$lib/ipc';
import type { ActionsStore } from '$stores/actions.svelte';
import { sanitizeAiErrorMessage } from './ai-redaction';
import type {
  AiCancelErrorCallback,
  AiGenerationHandle,
  AiGenerationTransport,
  AiStreamCancelReason,
  DomFocusElementLike,
} from './ai-types';
import { resolveDomFocusContext } from './dom-focus';
import type { DraftStore } from './store.svelte';
import type {
  AiConfirmedConfigBinding,
  AiShortcutPlatform,
  AiStreamApplyMode,
} from './types';

/** AiControls 控制器输入源（通过 getter 兼容 Svelte 5 响应式 props 与独立单测） */
export interface AiControlsControllerSource {
  getStore: () => DraftStore;
  getActions?: () => ActionsStore | null | undefined;
  getSnapshot?: () => RepoSnapshot | null | undefined;
  getAiConfigured?: () => boolean;
  getAiUnconfiguredReason?: () => string | null | undefined;
  getAllowAmendWithoutStaged?: () => boolean;
  getIsBusy?: () => boolean;
  getPlatform?: () => AiShortcutPlatform | undefined;
  getTransport?: () => AiGenerationTransport | undefined;
  getApplyMode?: () => AiStreamApplyMode;
  getWindowId?: () => string | undefined;
  /** 可选提供当前已确认的 AI 配置绑定（缺省自动读取 DraftStore.confirmedAiConfigBinding，P0-07） */
  getAiConfigBinding?: () => AiConfirmedConfigBinding | null | undefined;
  onGenerateStart?: (request: AiGenerateCommitRequest) => void;
  onGenerateCancel?: (reason: AiStreamCancelReason) => void;
  onCancelError?: AiCancelErrorCallback;
}

/** AiControls 键盘快捷键裁决与分发结果 */
export interface AiControlsShortcutResult {
  handled: boolean;
  triggered: boolean;
  reason:
    | 'dispatched_via_actions'
    | 'triggered_directly'
    | 'already_handled'
    | 'unmatched'
    | 'ignored_repeat'
    | 'scope_mismatch'
    | 'already_streaming'
    | 'disabled';
  disabledReason?: string | null;
  handle?: AiGenerationHandle;
}

/** 判断当前提交模式（普通 / Amend）下是否存在可发起 AI 生成的有效变更范围 */
export function canGenerateAiForCurrentMode(params: {
  store: DraftStore;
  snapshot: RepoSnapshot | null | undefined;
  allowAmendWithoutStaged: boolean;
}): boolean {
  const { store, snapshot, allowAmendWithoutStaged } = params;
  if (snapshot === undefined) {
    return true;
  }
  if (snapshot === null) {
    return false;
  }
  if (store.amend && !store.evaluateAmendAiReadiness(snapshot).allowed) {
    return false;
  }
  if (snapshot.allowedActions.hasStagedChanges) {
    return true;
  }
  return (
    allowAmendWithoutStaged &&
    store.amend &&
    snapshot.headKind !== 'Unborn' &&
    snapshot.conflictCount === 0 &&
    snapshot.operationKind === 'None' &&
    store.evaluateAmendAiReadiness(snapshot).allowed &&
    (store.amendBaseline === null || store.amendBaseline.canAmend)
  );
}

/** 计算当前禁用 AI 生成的明确中文原因（允许生成时返回 null） */
export function computeAiGenerateDisabledReason(params: {
  store: DraftStore;
  snapshot: RepoSnapshot | null | undefined;
  aiConfigured: boolean;
  customUnconfiguredReason: string | null | undefined;
  allowAmendWithoutStaged: boolean;
  isBusy: boolean;
}): string | null {
  const {
    store,
    snapshot,
    aiConfigured,
    customUnconfiguredReason,
    allowAmendWithoutStaged,
    isBusy,
  } = params;

  if (store.submitting) {
    return '正在执行 Git 提交，请稍候';
  }
  if (store.amend && store.amendBaselineLoading) {
    return '正在加载 Amend 基准信息，请稍候';
  }
  if (isBusy) {
    return '仓库正在执行其他写操作，请稍候';
  }
  if (snapshot !== undefined && store.repoId !== (snapshot?.repoId ?? null)) {
    return '正在同步当前仓库草稿绑定，请稍候';
  }
  if (snapshot === null || (snapshot === undefined && store.repoId === null)) {
    return '请先打开本地仓库后再使用 AI 生成';
  }
  if (!aiConfigured) {
    return customUnconfiguredReason && customUnconfiguredReason.trim().length > 0
      ? customUnconfiguredReason.trim()
      : '尚未配置 AI 接口或 API Key，请先在设置中完成配置';
  }
  if (store.amend) {
    const amendAiReadiness = store.evaluateAmendAiReadiness(snapshot);
    if (!amendAiReadiness.allowed) {
      return (
        amendAiReadiness.reason ??
        'Amend 基准信息尚未就绪，请先重新加载并确认 Amend 目标后再使用 AI 生成'
      );
    }
  }
  if (
    snapshot !== undefined &&
    snapshot !== null &&
    !canGenerateAiForCurrentMode({ store, snapshot, allowAmendWithoutStaged })
  ) {
    return '当前暂存区没有可生成的变更，请先暂存文件';
  }
  return null;
}

/** 构建用于动作目录裁决的运行时上下文（优先按真实 DOM 焦点解析，绝不硬编码误判为 composer，P1-17） */
export function buildAiControlsActionContext(params: {
  store: DraftStore;
  actions: ActionsStore | null;
  snapshot: RepoSnapshot | null | undefined;
  canGenerateForMode: boolean;
  isBusy: boolean;
  override?: Partial<ActionRuntimeContext>;
  eventTarget?: EventTarget | DomFocusElementLike | null;
}): ActionRuntimeContext {
  const {
    store,
    actions,
    snapshot,
    canGenerateForMode,
    isBusy,
    override,
    eventTarget,
  } = params;
  const hasRepo =
    snapshot !== undefined
      ? snapshot !== null && store.repoId === snapshot.repoId
      : store.repoId !== null;
  const hasUnstaged = snapshot
    ? snapshot.files.some((file) => file.worktreeStatus !== 'Unmodified')
    : false;

  let resolvedScope: FocusScope;
  let resolvedTextInput: boolean;
  if (
    override?.focusScope !== undefined &&
    override?.isTextInputFocused !== undefined
  ) {
    resolvedScope = override.focusScope;
    resolvedTextInput = override.isTextInputFocused;
  } else {
    const hasDomFocus =
      eventTarget !== undefined ||
      (typeof document !== 'undefined' &&
        document.activeElement !== null &&
        document.activeElement.tagName !== 'BODY');
    if (hasDomFocus) {
      const domFocus = resolveDomFocusContext(
        eventTarget ?? null,
        actions?.activeFocusScope ?? 'global',
      );
      resolvedScope = override?.focusScope ?? domFocus.focusScope;
      resolvedTextInput =
        override?.isTextInputFocused ?? domFocus.isTextInputFocused;
    } else {
      resolvedScope = override?.focusScope ?? actions?.activeFocusScope ?? 'global';
      resolvedTextInput =
        override?.isTextInputFocused ?? actions?.isTextInputFocused ?? false;
    }
  }

  return {
    focusScope: resolvedScope,
    isTextInputFocused: resolvedTextInput,
    hasRepo: override?.hasRepo ?? hasRepo,
    hasSelection: override?.hasSelection ?? false,
    hasStagedChanges: override?.hasStagedChanges ?? canGenerateForMode,
    hasUnstagedChanges: override?.hasUnstagedChanges ?? hasUnstaged,
    hasActiveOperation:
      override?.hasActiveOperation ??
      (snapshot !== null && snapshot !== undefined && snapshot.operationKind !== 'None'),
    hasUpstream: override?.hasUpstream ?? false,
    isBusy: override?.isBusy ?? (isBusy || store.submitting),
  };
}

/** 根据当前 DraftStore 的 AI 流与取消生命周期格式化面板状态提示文本 */
export function formatAiControlsStatusText(store: DraftStore): string {
  void store.cancelLifecycleVersion;
  switch (store.aiUiState) {
    case 'generating':
      return store.streamProgressMessage
        ? `AI 生成中 · ${sanitizeAiErrorMessage(store.streamProgressMessage)}`
        : 'AI 流式生成中...';
    case 'completed':
      return store.previewInvalidated
        ? 'AI 预览已失效（请重新生成）'
        : 'AI 提交信息已生成';
    case 'cancelled': {
      const reqId = store.activeStream?.requestId ?? null;
      const lifecycle = reqId !== null ? store.getCancelLifecycle(reqId) : null;
      if (lifecycle?.phase === 'cancelling') {
        return '正在请求底层取消（已丢弃本地旧帧并保留原稿）...';
      }
      if (lifecycle?.phase === 'cancel_failed') {
        return '底层取消失败，请点击重试取消（本地已停止接收旧帧）';
      }
      return store.cancelledByManualEdit
        ? '已因手动编辑中止（保留当前手改内容）'
        : '已停止生成（已保留原提交草稿）';
    }
    case 'error':
      return 'AI 生成失败（已保留原提交草稿）';
    case 'idle':
      return '就绪';
  }
}
