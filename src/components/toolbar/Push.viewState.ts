import type { CommandError } from '$lib/ipc';
import type { NonFastForwardRefreshStatus } from '../../app/repo-operation-state.svelte';
import { formatRefreshErrorForSyncOutcome } from '../../app/sync-outcome';
import { redactActivityText, redactCommandError } from './Activity.redact';
import { isPushAuthWaitingPhase } from './Push.helpers';
import type { PushProgressState } from './Push.types';

/** Push 控件本地非快进拒推记录（绑定仓库、分支与 HEAD OID，防止切仓/切分支/Pull 后残留） */
export interface PushLocalNonFastForwardRecord {
  repoId: string;
  branchName: string | null;
  headOid: string | null;
  detail: string | null;
  refreshFailed?: boolean;
  refreshError?: string | null;
  refreshStatus?: NonFastForwardRefreshStatus;
}

/** Push 控件本地交互产生的反馈状态切片（绑定仓库、选择代次与操作标识，供 Toolbar 外置反馈区严格校验消费） */
export interface PushLocalFeedbackState {
  repoId: string | null;
  selectionGeneration: number;
  operationToken: string | null;
  pendingPush: boolean;
  localCancelling: boolean;
  localError: CommandError | null;
  /** 本地错误关联的前端操作 ID（来自同步控制器或空值） */
  localErrorOperationId?: string | null;
  /** 本地错误关联的前端唯一错误实例令牌（区分同 code+message 且无后端 operationId 的错误） */
  localErrorToken?: string | null;
  localNonFastForwardRecord: PushLocalNonFastForwardRecord | null;
}

/** Push 控件当前上下文绑定键（用于核验本地非快进拒推记录是否仍归属当前仓库与分支） */
export interface PushNffBinding {
  repoId: string | null;
  branchName: string | null;
  headOid: string | null;
}

/** Push 控件派生展示状态快照（聚合外部同步态、本地在途态、非快进拒推与脱敏错误） */
export interface PushDerivedViewState {
  externalPushActive: boolean;
  anyExternalSyncActive: boolean;
  isRunning: boolean;
  activeOperationId: string | null;
  activePhase: string | null;
  activePercent: number | null;
  isAuthWaiting: boolean;
  authWaitingHint: string;
  activeProgressMessage: string | null;
  isCancelling: boolean;
  showNonFastForward: boolean;
  effectiveNonFastForwardDetail: string | null;
  effectiveNonFastForwardRefreshFailed: boolean;
  effectiveNonFastForwardRefreshError: string | null;
  effectiveNonFastForwardRefreshStatus: NonFastForwardRefreshStatus;
  effectiveError: CommandError | null;
  effectiveErrorSource: 'local' | 'external' | null;
  effectiveErrorOperationId: string | null;
  effectiveErrorToken: string | null;
}

/**
 * 纯派生 Push 控件运行态、系统认证提示、非快进拒推与当前应展示的脱敏错误：
 * 由 Push.svelte（独立内联反馈）与 Toolbar.svelte（主工具栏外置独立反馈条）同源复用。
 */
export function derivePushViewState(params: {
  pushState: PushProgressState | null;
  rejectedNonFastForward: boolean;
  nonFastForwardDetail: string | null;
  nonFastForwardRefreshFailed?: boolean;
  nonFastForwardRefreshError?: string | null;
  nonFastForwardRefreshStatus?: NonFastForwardRefreshStatus;
  currentNffBinding: PushNffBinding;
  pendingPush: boolean;
  localCancelling: boolean;
  localError: CommandError | null;
  localErrorOperationId?: string | null;
  localErrorToken?: string | null;
  localNonFastForwardRecord: PushLocalNonFastForwardRecord | null;
  dismissedExternalErrorRef: CommandError | null;
  dismissedExternalErrorToken?: string | null;
  dismissedExternalNff: boolean;
}): PushDerivedViewState {
  const {
    pushState,
    rejectedNonFastForward,
    nonFastForwardDetail,
    nonFastForwardRefreshFailed = false,
    nonFastForwardRefreshError = null,
    nonFastForwardRefreshStatus = undefined,
    currentNffBinding,
    pendingPush,
    localCancelling,
    localError,
    localErrorOperationId = null,
    localErrorToken = null,
    localNonFastForwardRecord,
    dismissedExternalErrorRef,
    dismissedExternalErrorToken = null,
    dismissedExternalNff,
  } = params;

  const externalPushActive =
    pushState !== null &&
    pushState.active &&
    (pushState.kind === 'push' || pushState.kind === null);

  const anyExternalSyncActive = pushState !== null && pushState.active;
  const isRunning = externalPushActive || pendingPush;
  const activeOperationId = externalPushActive
    ? (pushState?.operationId ?? null)
    : null;
  const activePhase = externalPushActive
    ? (pushState?.phase ?? 'Pushing')
    : pendingPush
      ? 'Pushing'
      : null;
  const activePercent =
    externalPushActive &&
    typeof pushState?.percent === 'number' &&
    Number.isFinite(pushState.percent)
      ? Math.max(0, Math.min(100, Math.round(pushState.percent)))
      : null;
  const isAuthWaiting =
    externalPushActive &&
    (pushState?.authWaiting === true || isPushAuthWaitingPhase(pushState?.phase));
  const authWaitingHint = redactActivityText(
    pushState?.authPromptHint && pushState.authPromptHint.trim().length > 0
      ? pushState.authPromptHint
      : '正在等待系统凭据助手或 SSH 交互认证完成…',
  );
  const activeProgressMessage =
    externalPushActive &&
    pushState?.message !== null &&
    pushState?.message !== undefined &&
    pushState.message.trim().length > 0
      ? redactActivityText(pushState.message.trim())
      : null;
  const isCancelling =
    (externalPushActive && pushState?.cancelling === true) || localCancelling;

  const activeLocalNonFastForward =
    localNonFastForwardRecord !== null &&
    currentNffBinding.repoId !== null &&
    localNonFastForwardRecord.repoId === currentNffBinding.repoId &&
    localNonFastForwardRecord.branchName === currentNffBinding.branchName &&
    localNonFastForwardRecord.headOid === currentNffBinding.headOid
      ? localNonFastForwardRecord
      : null;

  // P1-02 / P2-05 / P2-06：外部控制器已接管并裁决拒推状态时优先消费外部受控结果，
  // 避免组件本地记录用未清洗的原始刷新文案覆盖控制器或遮蔽补偿刷新收口更新；
  // 独立非受控组件未接入外部控制器时才回退消费 activeLocalNonFastForward。
  const hasExternalNonFastForward =
    rejectedNonFastForward && !dismissedExternalNff;

  const showNonFastForward =
    hasExternalNonFastForward || activeLocalNonFastForward !== null;

  const effectiveNonFastForwardDetail = hasExternalNonFastForward
    ? nonFastForwardDetail !== null && nonFastForwardDetail.trim().length > 0
      ? redactActivityText(nonFastForwardDetail.trim())
      : activeLocalNonFastForward !== null &&
          activeLocalNonFastForward.detail !== null
        ? redactActivityText(activeLocalNonFastForward.detail)
        : null
    : activeLocalNonFastForward !== null &&
        activeLocalNonFastForward.detail !== null
      ? redactActivityText(activeLocalNonFastForward.detail)
      : null;

  const effectiveNonFastForwardRefreshFailed = showNonFastForward
    ? hasExternalNonFastForward
      ? nonFastForwardRefreshFailed === true &&
        nonFastForwardRefreshStatus !== 'idle'
      : activeLocalNonFastForward?.refreshFailed === true &&
        activeLocalNonFastForward.refreshStatus !== 'idle'
    : false;

  const effectiveNonFastForwardRefreshStatus: NonFastForwardRefreshStatus =
    !effectiveNonFastForwardRefreshFailed
      ? 'idle'
      : hasExternalNonFastForward
        ? (nonFastForwardRefreshStatus ?? 'retrying')
        : (activeLocalNonFastForward?.refreshStatus ?? 'retrying');

  const rawNffRefreshError = !effectiveNonFastForwardRefreshFailed
    ? null
    : hasExternalNonFastForward
      ? typeof nonFastForwardRefreshError === 'string' &&
        nonFastForwardRefreshError.trim().length > 0
        ? nonFastForwardRefreshError.trim()
        : null
      : typeof activeLocalNonFastForward?.refreshError === 'string' &&
          activeLocalNonFastForward.refreshError.trim().length > 0
        ? activeLocalNonFastForward.refreshError.trim()
        : null;

  // 无论来源是外部控制器还是独立本地记录，均统一经业务终态清洗并脱敏，杜绝「同步写入已成功」前缀回流（P2-05）
  const effectiveNonFastForwardRefreshError =
    effectiveNonFastForwardRefreshFailed && rawNffRefreshError !== null
      ? formatRefreshErrorForSyncOutcome(
          redactActivityText(rawNffRefreshError),
          'rejected_non_fast_forward',
        )
      : null;

  const externalErrorToken = pushState?.lastErrorToken ?? null;
  const externalErrorOpId =
    pushState?.operationId ?? pushState?.lastOperationId ?? null;
  const hasVisibleExternalError =
    pushState?.lastError !== null &&
    pushState?.lastError !== undefined &&
    pushState.lastError !== dismissedExternalErrorRef &&
    (externalErrorToken === null ||
      externalErrorToken !== dismissedExternalErrorToken) &&
    (pushState.kind === 'push' || pushState.kind === null);

  const externalSupersedesLocalError =
    hasVisibleExternalError &&
    localError !== null &&
    ((externalErrorToken !== null && externalErrorToken !== localErrorToken) ||
      (externalErrorOpId !== null && externalErrorOpId !== localErrorOperationId));

  let effectiveError: CommandError | null = null;
  let effectiveErrorSource: 'local' | 'external' | null = null;
  let effectiveErrorOperationId: string | null = null;
  let effectiveErrorToken: string | null = null;

  if (externalSupersedesLocalError && pushState?.lastError) {
    effectiveError = redactCommandError(pushState.lastError);
    effectiveErrorSource = 'external';
    effectiveErrorOperationId = externalErrorOpId;
    effectiveErrorToken = externalErrorToken;
  } else if (localError !== null) {
    effectiveError = localError;
    effectiveErrorSource = 'local';
    effectiveErrorOperationId = localErrorOperationId;
    effectiveErrorToken = localErrorToken;
  } else if (hasVisibleExternalError && pushState?.lastError) {
    effectiveError = redactCommandError(pushState.lastError);
    effectiveErrorSource = 'external';
    effectiveErrorOperationId = externalErrorOpId;
    effectiveErrorToken = externalErrorToken;
  }

  return {
    externalPushActive,
    anyExternalSyncActive,
    isRunning,
    activeOperationId,
    activePhase,
    activePercent,
    isAuthWaiting,
    authWaitingHint,
    activeProgressMessage,
    isCancelling,
    showNonFastForward,
    effectiveNonFastForwardDetail,
    effectiveNonFastForwardRefreshFailed,
    effectiveNonFastForwardRefreshError,
    effectiveNonFastForwardRefreshStatus,
    effectiveError,
    effectiveErrorSource,
    effectiveErrorOperationId,
    effectiveErrorToken,
  };
}
