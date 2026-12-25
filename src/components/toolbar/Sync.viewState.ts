import type { CommandError } from '$lib/ipc';
import { redactActivityText, redactCommandError } from './Activity.redact';
import { isSyncAuthWaitingPhase } from './Sync.helpers';
import type { SyncOperationKind, SyncProgressState } from './Sync.types';

/** Sync 控件派生展示状态快照（聚合外部同步态与本地在途态、AuthWaiting 提示与脱敏错误） */
export interface SyncDerivedViewState {
  externalRelevantActive: boolean;
  anyExternalSyncActive: boolean;
  isRunning: boolean;
  activeKind: SyncOperationKind | null;
  activeOperationId: string | null;
  activePhase: string | null;
  activePercent: number | null;
  isAuthWaiting: boolean;
  authWaitingHint: string;
  activeProgressMessage: string | null;
  isCancelling: boolean;
  effectiveError: CommandError | null;
}

/**
 * 纯派生 Sync 控件运行态、进度、系统认证提示与当前应展示的脱敏错误：
 * 仅消费 fetch / pull 或未指明 kind 的外部同步状态，避免将 push 进度或错误混显在 Sync 区域。
 */
export function deriveSyncViewState(params: {
  syncState: SyncProgressState | null;
  pendingKind: 'fetch' | 'pull' | null;
  localCancelling: boolean;
  localError: CommandError | null;
  dismissedExternalErrorRef: CommandError | null;
}): SyncDerivedViewState {
  const {
    syncState,
    pendingKind,
    localCancelling,
    localError,
    dismissedExternalErrorRef,
  } = params;

  const externalRelevantActive =
    syncState !== null &&
    syncState.active &&
    (syncState.kind === null ||
      syncState.kind === 'fetch' ||
      syncState.kind === 'pull');

  const anyExternalSyncActive = syncState !== null && syncState.active;
  const isRunning = externalRelevantActive || pendingKind !== null;
  const activeKind: SyncOperationKind | null = externalRelevantActive
    ? (syncState?.kind ?? pendingKind)
    : pendingKind;
  const activeOperationId = externalRelevantActive
    ? (syncState?.operationId ?? null)
    : null;
  const activePhase = externalRelevantActive
    ? (syncState?.phase ?? (activeKind === 'pull' ? 'Pulling' : 'Fetching'))
    : pendingKind === 'pull'
      ? 'Pulling'
      : pendingKind === 'fetch'
        ? 'Fetching'
        : null;
  const activePercent =
    externalRelevantActive &&
    typeof syncState?.percent === 'number' &&
    Number.isFinite(syncState.percent)
      ? Math.max(0, Math.min(100, Math.round(syncState.percent)))
      : null;
  const isAuthWaiting =
    externalRelevantActive &&
    (syncState?.authWaiting === true || isSyncAuthWaitingPhase(syncState?.phase));
  const authWaitingHint = redactActivityText(
    syncState?.authPromptHint && syncState.authPromptHint.trim().length > 0
      ? syncState.authPromptHint
      : '正在等待系统凭据助手或 SSH 交互认证完成…',
  );
  const activeProgressMessage =
    externalRelevantActive &&
    syncState?.message !== null &&
    syncState?.message !== undefined &&
    syncState.message.trim().length > 0
      ? redactActivityText(syncState.message.trim())
      : null;
  const isCancelling =
    (externalRelevantActive && syncState?.cancelling === true) || localCancelling;

  const effectiveError: CommandError | null =
    localError !== null
      ? localError
      : syncState?.lastError !== null &&
          syncState?.lastError !== undefined &&
          syncState.lastError !== dismissedExternalErrorRef &&
          (syncState.kind === null ||
            syncState.kind === 'fetch' ||
            syncState.kind === 'pull')
        ? redactCommandError(syncState.lastError)
        : null;

  return {
    externalRelevantActive,
    anyExternalSyncActive,
    isRunning,
    activeKind,
    activeOperationId,
    activePhase,
    activePercent,
    isAuthWaiting,
    authWaitingHint,
    activeProgressMessage,
    isCancelling,
    effectiveError,
  };
}
