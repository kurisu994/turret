// Amend 模式切换、HEAD 漂移保护、目标确认与快照元数据同步动作编排

import type { HeadKind, RepoOperationKind, RepoSnapshot } from '$lib/ipc';
import type { AiStreamCancelReason } from './ai-types';
import { getAmendUnavailableReason } from './amend-baseline';
import { isRepoMetadataCleanForAmend } from './amend-readiness';
import { fetchAndApplyAmendBaseline, type AmendSyncPort } from './amend-sync';
import type {
  AmendBaselineLoader,
  AmendBaselineState,
  AmendToggleResult,
  AppError,
  ConfirmAmendTargetOptions,
  PreAmendDraftBackup,
  SetAmendOptions,
} from './types';

/** Amend 模式转换动作所需的最小状态端口 */
export interface AmendModeActionPort {
  readonly syncPort: AmendSyncPort;
  readonly isDisposed: () => boolean;
  readonly getRepoId: () => string | null;
  readonly getDraftText: () => { subject: string; body: string };
  readonly getRepoMeta: () => {
    knownHeadOid: string | null;
    hasKnownHeadOid: boolean;
    knownHeadKind: HeadKind | null;
    knownOperationKind: RepoOperationKind;
    knownConflictCount: number;
  };
  readonly getAmendState: () => {
    amend: boolean;
    amendBaseline: AmendBaselineState | null;
    amendBaselineLoading: boolean;
    amendBaselineError: AppError | null;
    amendTargetConfirmationRequired: boolean;
    amendDriftedFromHeadOid: string | null;
  };
  readonly resolveAmendBaselineLoader: (
    override?: AmendBaselineLoader,
    useRememberedForRepoId?: string | null,
  ) => AmendBaselineLoader | null;
  readonly cancelPendingRequests: () => void;
  readonly bumpBaselineRequestSeqOnly: () => void;
  readonly enterAmendMode: (backup: PreAmendDraftBackup) => void;
  readonly setAmendEnabledRaw: (enabled: boolean, loading: boolean) => void;
  readonly setAmendBaselineError: (error: AppError | null) => void;
  readonly clearStaleBaselineIfNotAmend: (nextHeadOid: string | null) => void;
  readonly markHeadDriftedWhileAmend: (prevHeadOid: string | null) => void;
  readonly applyConfirmedTarget: (applyBaselineMessage: boolean) => void;
  readonly clearStaleBlockedMetadataError: () => void;
  readonly restorePreAmendDraftAndResetFields: (options?: {
    preserveBaseline?: AmendBaselineState | null;
    preserveError?: AppError | null;
    preserveEditedDuringLoad?: boolean;
  }) => void;
  readonly loadAmendBaseline: (
    loaderOverride?: AmendBaselineLoader,
  ) => Promise<AmendToggleResult>;
  readonly invalidateAiPreview: (reason: AiStreamCancelReason) => void;
  readonly persistAllSlots: () => void;
}

/**
 * 统一处理当前仓库 HEAD 发生漂移时的 Amend 基准失效、保稿、目标确认门控与自动重载（R1-P1-01）。
 */
export function handleAmendHeadDriftAction(
  port: AmendModeActionPort,
  prevHeadOid: string | null,
  nextHeadOid: string | null,
): void {
  port.cancelPendingRequests();

  const meta = port.getRepoMeta();
  const state = port.getAmendState();
  if (nextHeadOid === null && meta.knownHeadKind === 'Unborn' && state.amend) {
    port.restorePreAmendDraftAndResetFields({
      preserveBaseline: null,
      preserveError: null,
    });
    return;
  }

  if (state.amend) {
    port.markHeadDriftedWhileAmend(prevHeadOid);
    port.persistAllSlots();

    const currentRepoId = port.getRepoId();
    if (nextHeadOid !== null && currentRepoId !== null && currentRepoId.trim().length > 0) {
      const reloadLoader = port.resolveAmendBaselineLoader(undefined, currentRepoId);
      if (reloadLoader !== null) {
        void fetchAndApplyAmendBaseline(
          port.syncPort,
          reloadLoader,
          currentRepoId,
          false,
          {
            preserveUserDraft: true,
            keepConfirmationRequired: true,
          },
        );
      }
    }
    return;
  }

  port.clearStaleBaselineIfNotAmend(nextHeadOid);
}

/**
 * 用户在 HEAD 发生漂移并重新加载新 HEAD 基准后显式确认以新 HEAD 作为 Amend 目标（R1-P1-01）。
 */
export function confirmAmendTargetAction(
  port: AmendModeActionPort,
  options?: ConfirmAmendTargetOptions,
): boolean {
  const currentRepoId = port.getRepoId();
  const state = port.getAmendState();
  if (
    port.isDisposed() ||
    !state.amend ||
    state.amendBaselineLoading ||
    state.amendBaseline === null ||
    currentRepoId === null ||
    state.amendBaseline.repoId !== currentRepoId ||
    !state.amendBaseline.hasHead ||
    !state.amendBaseline.canAmend
  ) {
    return false;
  }
  const meta = port.getRepoMeta();
  if (
    meta.hasKnownHeadOid &&
    (meta.knownHeadOid === null || state.amendBaseline.headOid !== meta.knownHeadOid)
  ) {
    return false;
  }

  port.applyConfirmedTarget(options?.applyBaselineMessage === true);
  port.persistAllSlots();
  return true;
}

/**
 * 切换 `--amend` 提交模式（支持可逆原稿恢复、AI 竞态中止与异步加载 AmendBaseline）。
 */
export function setAmendModeAction(
  port: AmendModeActionPort,
  value: boolean,
  options?: SetAmendOptions,
): Promise<AmendToggleResult> {
  const state = port.getAmendState();
  if (port.isDisposed()) {
    return Promise.resolve({
      ok: false,
      amend: state.amend,
      stale: false,
      baseline: state.amendBaseline,
      error: {
        code: 'InvalidInput',
        message: '当前草稿状态库已销毁，无法切换 Amend 模式。',
        retryable: false,
        details: null,
      },
    });
  }

  const currentRepoId = port.getRepoId();
  const meta = port.getRepoMeta();

  if (value) {
    const preReason = getAmendUnavailableReason({
      hasRepo: currentRepoId !== null,
      headKind: meta.knownHeadKind,
      operationKind: meta.knownOperationKind,
      conflictCount: meta.knownConflictCount,
    });
    if (preReason !== null) {
      const blockedErr: AppError = {
        code: meta.knownConflictCount > 0 ? 'RepoConflict' : 'InvalidInput',
        message: preReason,
        retryable: false,
        details: {
          reason: 'amend_unavailable',
          headKind: meta.knownHeadKind,
          operationKind: meta.knownOperationKind,
          conflictCount: meta.knownConflictCount,
        },
      };
      port.setAmendBaselineError(blockedErr);
      port.persistAllSlots();
      return Promise.resolve({
        ok: false,
        amend: false,
        stale: false,
        baseline: state.amendBaseline,
        error: blockedErr,
      });
    }

    if (state.amend) {
      if (options?.forceReload === true) {
        return port.loadAmendBaseline(options.baselineLoader);
      }
      return Promise.resolve({
        ok: true,
        amend: true,
        stale: false,
        baseline: state.amendBaseline,
        error: state.amendBaselineError,
      });
    }

    // 先中止在途 AI 生成（direct 模式下先还原真实普通原稿），再捕获干净原稿备份并切换模式
    port.invalidateAiPreview('amend_toggled');
    const cleanDraft = port.getDraftText();
    port.enterAmendMode({
      subject: cleanDraft.subject,
      body: cleanDraft.body,
    });
    port.persistAllSlots();

    const effectiveLoader = port.resolveAmendBaselineLoader(options?.baselineLoader, null);
    if (
      effectiveLoader === null ||
      currentRepoId === null ||
      currentRepoId.trim().length === 0
    ) {
      return Promise.resolve({
        ok: true,
        amend: true,
        stale: false,
        baseline: port.getAmendState().amendBaseline,
        error: null,
      });
    }

    return fetchAndApplyAmendBaseline(port.syncPort, effectiveLoader, currentRepoId, true);
  }

  // 取消勾选 Amend：立即作废在途基准请求与 AI 流并无损恢复原稿
  port.cancelPendingRequests();
  if (
    !state.amend &&
    !state.amendBaselineLoading &&
    state.amendBaseline === null &&
    state.amendBaselineError === null &&
    !state.amendTargetConfirmationRequired
  ) {
    return Promise.resolve({
      ok: true,
      amend: false,
      stale: false,
      baseline: null,
      error: null,
    });
  }

  const wasAmend = state.amend;
  port.setAmendEnabledRaw(false, false);
  if (wasAmend) {
    port.invalidateAiPreview('amend_toggled');
  }
  port.restorePreAmendDraftAndResetFields({
    preserveBaseline: null,
    preserveError: null,
    preserveEditedDuringLoad: false,
  });

  return Promise.resolve({
    ok: true,
    amend: false,
    stale: false,
    baseline: null,
    error: null,
  });
}

/** 响应仓库快照元数据变化：Unborn 时安全退出 Amend，阻断解除时清理陈旧不可用基准与错误 */
export function handleAmendRepoMetadataSyncedAction(
  port: AmendModeActionPort,
  snapshot: RepoSnapshot,
  metadataChanged: boolean,
): void {
  const state = port.getAmendState();
  if (snapshot.headKind === 'Unborn' && state.amend) {
    port.bumpBaselineRequestSeqOnly();
    port.invalidateAiPreview('head_changed');
    port.restorePreAmendDraftAndResetFields({
      preserveBaseline: null,
      preserveError: null,
    });
    return;
  }

  const meta = port.getRepoMeta();
  if (metadataChanged && !state.amend && isRepoMetadataCleanForAmend(meta)) {
    port.clearStaleBlockedMetadataError();
  }

  if (metadataChanged) {
    port.persistAllSlots();
  }
}
