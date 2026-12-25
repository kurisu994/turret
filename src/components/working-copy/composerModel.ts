// Working Copy 提交编写面板纯视图模型：Amend 门控、提交禁用原因、AI 流状态文案与脱敏诊断派生
import type { CommandError, RepoSnapshot } from '$lib/ipc';
import {
  getAmendUnavailableReason,
  getCommitErrorGuidance,
  sanitizeAiError,
  sanitizeAiErrorMessage,
  type AiStreamCancelReason,
  type AiStreamPhase,
  type AmendBaselineState,
  type DraftStore,
} from '$stores/draft.svelte';
import {
  extractHookStageDiagnostic,
  type HookStageDiagnosticInfo,
} from './composerInputSync';

/** 跨仓失配防护后的草稿与预览展示快照 */
export interface ComposerDraftDisplay {
  subject: string;
  body: string;
  noVerify: boolean;
  amend: boolean;
  amendLoading: boolean;
  amendBaseline: AmendBaselineState | null;
  amendTargetConfirmationRequired: boolean;
  amendDriftedFromHeadOid: string | null;
  subjectLength: number;
  subjectOverLimit: boolean;
  bodyMaxLineLength: number;
  bodyOverLimit: boolean;
  hasPreviewContent: boolean;
  canAdoptCurrentPreview: boolean;
  showAiPreview: boolean;
}

/** 按仓库绑定一致性裁决对外展示的草稿、Amend 与 AI 预览状态（失配时一律返回安全空态） */
export function resolveComposerDraftDisplay(
  store: DraftStore,
  isRepoBindingMismatch: boolean,
  effectiveBusy: boolean,
): ComposerDraftDisplay {
  if (isRepoBindingMismatch) {
    return {
      subject: '',
      body: '',
      noVerify: false,
      amend: false,
      amendLoading: false,
      amendBaseline: null,
      amendTargetConfirmationRequired: false,
      amendDriftedFromHeadOid: null,
      subjectLength: 0,
      subjectOverLimit: false,
      bodyMaxLineLength: 0,
      bodyOverLimit: false,
      hasPreviewContent: false,
      canAdoptCurrentPreview: false,
      showAiPreview: false,
    };
  }
  return {
    subject: store.subject,
    body: store.body,
    noVerify: store.noVerify,
    amend: store.amend,
    amendLoading: store.amendBaselineLoading,
    amendBaseline: store.amendBaseline,
    amendTargetConfirmationRequired: store.amendTargetConfirmationRequired,
    amendDriftedFromHeadOid: store.amendDriftedFromHeadOid,
    subjectLength: store.subjectLength,
    subjectOverLimit: store.subjectOverLimit,
    bodyMaxLineLength: store.bodyMaxLineLength,
    bodyOverLimit: store.bodyOverLimit,
    hasPreviewContent:
      store.previewSubject.trim().length > 0 ||
      store.previewBody.trim().length > 0 ||
      store.streamBuffer.trim().length > 0,
    canAdoptCurrentPreview: store.canAdoptPreview && !effectiveBusy,
    showAiPreview:
      store.streamPhase !== 'idle' ||
      store.streamBuffer.length > 0 ||
      store.streamError !== null ||
      store.cancelledByManualEdit,
  };
}

/** Amend 展示与提交门控推导输入 */
export interface AmendViewModelInput {
  isRepoBindingMismatch: boolean;
  storeRepoId: string | null;
  displayAmend: boolean;
  displayAmendLoading: boolean;
  displayAmendBaseline: AmendBaselineState | null;
  displayAmendTargetConfirmationRequired: boolean;
  currentEffectiveHeadOid: string | null;
  effectiveSnapshot: RepoSnapshot | null | undefined;
  hasStagedChanges: boolean;
  isAmendReady: boolean;
  storeAmendNotReadyReason: string | null;
  storeAmendDisabledReason: string | null;
  effectiveBusy: boolean;
}

/** Amend 展示与提交门控推导结果 */
export interface AmendViewModel {
  isAmendBaselineMatchedForHead: boolean;
  amendNotReadyReason: string | null;
  amendDisabledReason: string | null;
  showAmendTargetConfirmationBanner: boolean;
  amendCheckboxDisabled: boolean;
  isMessageOnlyAmend: boolean;
}

/** 提交主按钮禁用原因判定输入 */
export interface SubmitDisabledReasonInput {
  submitting: boolean;
  refreshInFlight: boolean;
  displayAmendLoading: boolean;
  isBusy: boolean;
  isRepoBindingMismatch: boolean;
  effectiveSnapshot: RepoSnapshot | null | undefined;
  requiresRefreshReview: boolean;
  snapshotAppliedForReview: boolean;
  minRequiredStateVersion: number | null;
  minRequiredIndexVersion: number | null;
  displayAmend: boolean;
  amendDisabledReason: string | null;
  isAmendReady: boolean;
  amendNotReadyReason: string | null;
  hasStagedChanges: boolean;
  displayAmendBaseline: AmendBaselineState | null;
  hasSubject: boolean;
}

/** 诊断面板与错误脱敏推导输入 */
export interface ComposerDiagnosticsInput {
  isRepoBindingMismatch: boolean;
  submitting: boolean;
  refreshInFlight: boolean;
  requiresRefreshReview: boolean;
  amendBaselineError: CommandError | null;
  streamError: CommandError | null;
  lastError: CommandError | null;
  lastErrorStderr: string | null;
  hookLogs: readonly string[];
  /** 发起本次失败提交时的 expectedIndexVersion 基准 */
  submittedIndexVersion?: number | null;
  /** 失败后从错误载荷或写后重扫快照观测到的最新 indexVersion */
  latestIndexVersion?: number | null;
}

/** 诊断面板与错误脱敏推导结果 */
export interface ComposerDiagnosticsModel {
  sanitizedAmendError: CommandError | null;
  sanitizedStreamError: CommandError | null;
  sanitizedLastError: CommandError | null;
  sanitizedLastErrorStderr: string | null;
  sanitizedHookLogs: readonly string[];
  hookStage: HookStageDiagnosticInfo | null;
  hasOutputDetails: boolean;
  showHookPanel: boolean;
  errorGuidance: string | null;
}

/** 优先采用比外部传入快照更新的同仓刷新快照，防止旧版本覆盖刷新结果 */
export function resolveEffectiveSnapshot(
  snapshot: RepoSnapshot | null | undefined,
  refreshedSnapshot: RepoSnapshot | null,
): RepoSnapshot | null | undefined {
  if (snapshot === undefined || snapshot === null) {
    return snapshot;
  }
  if (
    refreshedSnapshot !== null &&
    refreshedSnapshot.repoId === snapshot.repoId &&
    (refreshedSnapshot.stateVersion > snapshot.stateVersion ||
      refreshedSnapshot.indexVersion > snapshot.indexVersion)
  ) {
    return refreshedSnapshot;
  }
  return snapshot;
}

/** 计算 Amend 基准匹配态、不可用原因、漂移确认横幅显隐与仅改说明模式 */
export function evaluateAmendViewModel(input: AmendViewModelInput): AmendViewModel {
  const {
    isRepoBindingMismatch,
    storeRepoId,
    displayAmend,
    displayAmendLoading,
    displayAmendBaseline,
    displayAmendTargetConfirmationRequired,
    currentEffectiveHeadOid,
    effectiveSnapshot,
    hasStagedChanges,
    isAmendReady,
    storeAmendNotReadyReason,
    storeAmendDisabledReason,
    effectiveBusy,
  } = input;

  const isAmendBaselineMatchedForHead =
    !isRepoBindingMismatch &&
    displayAmend &&
    !displayAmendLoading &&
    displayAmendBaseline !== null &&
    displayAmendBaseline.repoId === storeRepoId &&
    displayAmendBaseline.hasHead &&
    displayAmendBaseline.canAmend &&
    (currentEffectiveHeadOid === null ||
      displayAmendBaseline.headOid === currentEffectiveHeadOid.trim().toLowerCase());

  const amendNotReadyReason =
    isRepoBindingMismatch || !displayAmend
      ? null
      : (storeAmendNotReadyReason ??
          (!isAmendReady
            ? 'Amend 基准信息尚未就绪或与当前 HEAD 不匹配，请先重新加载并确认 Amend 目标后再提交'
            : null));

  let amendDisabledReason: string | null;
  if (isRepoBindingMismatch) {
    amendDisabledReason = '正在同步当前仓库草稿绑定，请稍候';
  } else if (effectiveSnapshot === null) {
    amendDisabledReason = '请先打开本地仓库后再启用 Amend';
  } else if (effectiveSnapshot !== undefined) {
    amendDisabledReason = getAmendUnavailableReason({
      hasRepo: true,
      headKind: effectiveSnapshot.headKind,
      operationKind: effectiveSnapshot.operationKind,
      conflictCount: effectiveSnapshot.conflictCount,
      baseline: displayAmendBaseline,
    });
  } else {
    amendDisabledReason = storeAmendDisabledReason;
  }

  const showAmendTargetConfirmationBanner =
    !isRepoBindingMismatch &&
    displayAmend &&
    amendDisabledReason === null &&
    (displayAmendTargetConfirmationRequired || (!displayAmendLoading && !isAmendReady));

  // 已勾选 Amend 时即使外部刚出现冲突/操作也允许取消勾选以无损恢复原稿
  const amendCheckboxDisabled =
    effectiveBusy ||
    isRepoBindingMismatch ||
    (!displayAmend && amendDisabledReason !== null);

  const isMessageOnlyAmend =
    !isRepoBindingMismatch &&
    displayAmend &&
    effectiveSnapshot !== undefined &&
    effectiveSnapshot !== null &&
    !hasStagedChanges &&
    amendDisabledReason === null &&
    isAmendReady &&
    displayAmendBaseline !== null &&
    displayAmendBaseline.allowMessageOnlyAmend;

  return {
    isAmendBaselineMatchedForHead,
    amendNotReadyReason,
    amendDisabledReason,
    showAmendTargetConfirmationBanner,
    amendCheckboxDisabled,
    isMessageOnlyAmend,
  };
}

/** 按严格优先级判定当前提交按钮是否禁用及对应中文原因 */
export function resolveSubmitDisabledReason(
  input: SubmitDisabledReasonInput,
): string | null {
  if (input.submitting) {
    return '正在执行提交，请稍候';
  }
  if (input.refreshInFlight) {
    return '正在刷新最新仓库快照，请稍候';
  }
  if (input.displayAmendLoading) {
    return '正在加载 Amend 基准信息，请稍候';
  }
  if (input.isBusy) {
    return '仓库正在执行其他操作，请稍候';
  }
  if (input.isRepoBindingMismatch) {
    return '正在同步当前仓库草稿绑定，请稍候';
  }
  if (input.effectiveSnapshot === null) {
    return '请先打开本地仓库后再执行提交';
  }
  if (input.requiresRefreshReview) {
    return input.snapshotAppliedForReview
      ? '最新仓库快照已刷新，请先确认最新暂存内容后再重试提交'
      : '仓库或暂存区已变更，请先刷新并确认最新快照后再重试提交';
  }

  const isSnapshotBehindRequired =
    input.effectiveSnapshot !== undefined &&
    ((input.minRequiredStateVersion !== null &&
      input.effectiveSnapshot.stateVersion < input.minRequiredStateVersion) ||
      (input.minRequiredIndexVersion !== null &&
        input.effectiveSnapshot.indexVersion < input.minRequiredIndexVersion));

  if (isSnapshotBehindRequired) {
    return '当前仓库快照版本已过期，请刷新最新快照后再重试提交';
  }

  if (input.effectiveSnapshot !== undefined) {
    if (input.effectiveSnapshot.conflictCount > 0) {
      return '工作区存在未解决冲突，请先解决冲突并暂存';
    }
    if (!input.displayAmend && !input.effectiveSnapshot.allowedActions.canCommit) {
      return '当前暂存区没有可提交的变更';
    }
    if (input.displayAmend) {
      if (input.amendDisabledReason !== null) {
        return input.amendDisabledReason;
      }
      if (!input.isAmendReady) {
        return (
          input.amendNotReadyReason ??
          'Amend 基准尚未就绪或 HEAD 已发生变化，请先重新加载并确认 Amend 目标后再提交'
        );
      }
      if (
        !input.hasStagedChanges &&
        (input.displayAmendBaseline === null ||
          !input.displayAmendBaseline.allowMessageOnlyAmend)
      ) {
        return '当前仓库状态不允许仅修改提交说明的 Amend';
      }
    }
  } else if (input.displayAmend) {
    if (input.amendDisabledReason !== null) {
      return input.amendDisabledReason;
    }
    if (!input.isAmendReady) {
      return (
        input.amendNotReadyReason ??
        'Amend 基准尚未就绪或 HEAD 已发生变化，请先重新加载并确认 Amend 目标后再提交'
      );
    }
  }

  if (!input.hasSubject) {
    return '请先输入提交标题（Subject）';
  }
  return null;
}

/** 计算提交主按钮文案（提交中 / 仅改说明 Amend / Amend Commit / Commit） */
export function resolveCommitButtonLabel(
  submitting: boolean,
  displayAmend: boolean,
  isMessageOnlyAmend: boolean,
): string {
  if (submitting) {
    return '提交中...';
  }
  if (displayAmend) {
    return isMessageOnlyAmend ? 'Amend（仅改说明）' : 'Amend Commit';
  }
  return 'Commit';
}

/** 将 AI 流式生成阶段映射为中文状态徽标文案 */
export function resolveAiStreamStatusLabel(
  streamPhase: AiStreamPhase,
  previewInvalidated: boolean,
  cancelledByManualEdit: boolean,
): string {
  if (previewInvalidated && streamPhase === 'completed') {
    return '预览已失效（不可采纳）';
  }
  switch (streamPhase) {
    case 'streaming':
      return '流式生成中...';
    case 'completed':
      return '生成完成';
    case 'failed':
      return '生成失败（原草稿已保留）';
    case 'cancelled':
      return cancelledByManualEdit
        ? '已因手动编辑中止（原草稿已保留）'
        : '已中止（原草稿已保留）';
    case 'idle':
      return '空闲';
  }
}

/** 根据失效原因生成 AI 预览不可采纳说明文案 */
export function resolvePreviewInvalidationNote(
  streamPhase: AiStreamPhase,
  previewInvalidated: boolean,
  previewInvalidReason: AiStreamCancelReason | null,
  cancelledByManualEdit: boolean,
): string | null {
  if (!previewInvalidated || cancelledByManualEdit) {
    return null;
  }
  switch (previewInvalidReason) {
    case 'index_changed':
      return '暂存区内容已发生变化，当前 AI 预览已失效且禁止采纳，请重新生成。';
    case 'head_changed':
      return '仓库 HEAD 提交已发生变化，当前 AI 预览已失效且禁止采纳，请重新生成。';
    case 'amend_toggled':
      return '提交模式（Amend）已切换，当前 AI 预览已失效且禁止采纳，请重新生成。';
    case 'committed':
      return '提交已完成，旧 AI 预览已自动失效。';
    case 'manual_edit':
      return '检测到草稿已手动修改，旧 AI 预览已失效且禁止采纳。';
    case 'user_cancel':
      return '本次 AI 流式生成已取消，未完成预览禁止采纳，原草稿已完整保留。';
    case 'repo_switch':
      return '仓库上下文已切换，旧 AI 预览已失效。';
    default:
      return streamPhase === 'failed'
        ? null
        : '当前 AI 预览已失效且禁止采纳，原草稿已完整保留。';
  }
}

/** 统一脱敏 Composer 展示出口的各类错误、stderr 与 Hook 日志，避免泄露密钥或凭据 */
export function buildComposerDiagnostics(
  input: ComposerDiagnosticsInput,
): ComposerDiagnosticsModel {
  if (input.isRepoBindingMismatch) {
    return {
      sanitizedAmendError: null,
      sanitizedStreamError: null,
      sanitizedLastError: null,
      sanitizedLastErrorStderr: null,
      sanitizedHookLogs: [],
      hookStage: null,
      hasOutputDetails: false,
      showHookPanel: false,
      errorGuidance: null,
    };
  }

  const sanitizedAmendError = sanitizeAiError(input.amendBaselineError);
  const sanitizedStreamError = sanitizeAiError(input.streamError);
  const sanitizedLastError = sanitizeAiError(input.lastError);
  const sanitizedLastErrorStderr =
    input.lastErrorStderr === null
      ? null
      : sanitizeAiErrorMessage(input.lastErrorStderr);
  const sanitizedHookLogs = input.hookLogs.map((line) =>
    sanitizeAiErrorMessage(line),
  );
  const hookStage = extractHookStageDiagnostic({
    error: sanitizedLastError,
    stderr: sanitizedLastErrorStderr,
    hookLogs: sanitizedHookLogs,
    submittedIndexVersion: input.submittedIndexVersion,
    latestIndexVersion: input.latestIndexVersion,
  });
  const hasOutputDetails =
    sanitizedLastErrorStderr !== null || sanitizedHookLogs.length > 0;
  const showHookPanel =
    input.submitting ||
    input.refreshInFlight ||
    input.requiresRefreshReview ||
    sanitizedLastError !== null ||
    hasOutputDetails;
  const errorGuidance =
    sanitizedLastError !== null ? getCommitErrorGuidance(sanitizedLastError) : null;

  return {
    sanitizedAmendError,
    sanitizedStreamError,
    sanitizedLastError,
    sanitizedLastErrorStderr,
    sanitizedHookLogs,
    hookStage,
    hasOutputDetails,
    showHookPanel,
    errorGuidance,
  };
}
